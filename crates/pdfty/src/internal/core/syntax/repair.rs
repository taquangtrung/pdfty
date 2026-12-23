//! Rebuilds the cross-reference data by scanning the file.
//!
//! Used when `startxref`, a table, or an offset is wrong. Every `n g obj` in
//! the file is indexed (a later one replaces an earlier one with the same
//! number, as an incremental update would), trailers are merged in file
//! order, and the members of object streams are added for numbers not found
//! directly.

use std::collections::{BTreeMap, BTreeSet};

use crate::internal::core::error::Result;
use crate::internal::core::syntax::lexer::{Token, is_regular, is_whitespace};
use crate::internal::core::syntax::object::{Dictionary, Object, ObjectId};
use crate::internal::core::syntax::object_stream::ObjectStream;
use crate::internal::core::syntax::parser::Parser;
use crate::internal::core::syntax::reader::ObjectReader;
use crate::internal::core::syntax::xref::{CompressedEntry, InFileEntry, Xref, XrefEntry};

// ========================================================================
// Constants
// ========================================================================

const OBJ: &[u8] = b"obj";
const TRAILER: &[u8] = b"trailer";
const TRAILER_KEYS: [&[u8]; 4] = [b"Encrypt", b"ID", b"Info", b"Root"];

// ========================================================================
// Data Structures
// ========================================================================

/// An `n g obj` header found by scanning.
#[derive(Clone, Copy, Debug)]
struct ScannedHeader {
    generation: u16,
    number: u32,
    start: usize,
}

/// Digits found by scanning backwards.
#[derive(Clone, Copy, Debug)]
struct ScannedNumber {
    start: usize,
    value: u64,
}

/// What the scan noticed while reading every object.
#[derive(Debug, Default)]
struct FoundObjects {
    catalog: Option<ObjectId>,
    /// Page objects, kept in case the catalog is lost.
    pages: BTreeSet<ObjectId>,
}

// ========================================================================
// Repair
// ========================================================================

/// Scans the whole file and builds cross-reference data from what is there.
pub(crate) fn rebuild_xref(reader: &ObjectReader<'_>) -> Result<Xref> {
    let size = usize::try_from(reader.source.size()).unwrap_or(usize::MAX);
    let data = reader.source.read_at(0, size)?;
    let mut entries = BTreeMap::new();
    let mut trailer = scan_trailers(&data, reader);
    let mut found = FoundObjects::default();
    let mut compressed = BTreeMap::new();
    for (number, copies) in scan_objects(&data) {
        reader.limits.check_cancelled()?;
        // The newest copy that reads, as a file cut short inside its last
        // copy keeps the one before, so less of the file is lost.
        let readable = copies
            .iter()
            .rev()
            .find_map(|copy| reader.read_indirect(copy.offset, &|_| None).ok().map(|object| (*copy, object)));
        let Some((copy, object)) = readable else {
            if let Some(&last) = copies.last() {
                entries.insert(number, XrefEntry::InFile(last));
            }
            continue;
        };
        entries.insert(number, XrefEntry::InFile(copy));
        let Ok(dict) = object.object.as_dict() else { continue };
        if dict.has_type(b"XRef") {
            // A `trailer` dictionary's keys win: an XRef stream only
            // fills in what is missing.
            fill_trailer_keys(&mut trailer, dict);
        } else if dict.has_type(b"ObjStm")
            && let Ok(stream) = object.object.as_stream()
            && let Ok(parsed) = ObjectStream::parse(stream, reader.limits)
        {
            for (index, member) in parsed.members().iter().enumerate() {
                // The catalog and pages of a file with object streams are often inside them.
                if let Ok(member_object) = parsed.object_at(index, reader.limits)
                    && let Ok(member_dict) = member_object.as_dict()
                {
                    found.note(ObjectId::new(member.number, 0), member_dict);
                }
                let index = u32::try_from(index).unwrap_or(u32::MAX);
                compressed.entry(member.number).or_insert(CompressedEntry { index, stream: number });
            }
        } else {
            found.note(object.id, dict);
        }
    }
    for (number, entry) in compressed {
        entries.entry(number).or_insert(XrefEntry::Compressed(entry));
    }
    if trailer.get(b"Root").is_none()
        && let Some(catalog) = found.catalog
    {
        trailer.insert(b"Root", catalog);
    }
    if let Some(&last) = entries.keys().next_back() {
        trailer.insert(b"Size", i64::from(last) + 1);
    }
    let orphan_pages = if trailer.get(b"Root").is_none() { found.pages.into_iter().collect() } else { Vec::new() };
    Ok(Xref { entries, orphan_pages, startxref: None, trailer })
}

/// Finds every `n g obj`, and returns each object number's copies in file
/// order.
fn scan_objects(data: &[u8]) -> BTreeMap<u32, Vec<InFileEntry>> {
    let mut found = BTreeMap::new();
    for position in find_all(data, OBJ) {
        let after = position + OBJ.len();
        let preceded_by_space = position > 0 && is_whitespace(data[position - 1]);
        if !preceded_by_space || data.get(after).is_some_and(|&b| is_regular(b)) {
            continue;
        }
        let Some(header) = header_before(data, position) else { continue };
        let copy = InFileEntry { generation: header.generation, offset: header.start as u64 };
        found.entry(header.number).or_insert_with(Vec::new).push(copy);
    }
    found
}

/// Reads `n g` backwards from `obj` at `end`, returning where `n` starts.
fn header_before(data: &[u8], end: usize) -> Option<ScannedHeader> {
    let generation = number_before(data, end)?;
    let number = number_before(data, generation.start)?;
    Some(ScannedHeader {
        generation: u16::try_from(generation.value).ok()?,
        number: u32::try_from(number.value).ok()?,
        start: number.start,
    })
}

/// Reads the digits that end, after whitespace, just before `end`.
fn number_before(data: &[u8], end: usize) -> Option<ScannedNumber> {
    let digits_end = end - data[..end].iter().rev().take_while(|&&b| is_whitespace(b)).count();
    let digits_start = digits_end - data[..digits_end].iter().rev().take_while(|b| b.is_ascii_digit()).count();
    let at_token_start = digits_start == 0 || !is_regular(data[digits_start - 1]);
    if digits_start == digits_end || !at_token_start || digits_end == end {
        return None;
    }
    let value = std::str::from_utf8(&data[digits_start..digits_end]).ok()?.parse().ok()?;
    Some(ScannedNumber { start: digits_start, value })
}

/// Merges every `trailer` dictionary in file order, newer keys winning.
fn scan_trailers(data: &[u8], reader: &ObjectReader<'_>) -> Dictionary {
    let mut trailer = Dictionary::new();
    for position in find_all(data, TRAILER) {
        let after = position + TRAILER.len();
        let mut parser = Parser::new(&data[after..], after as u64, true, reader.limits);
        if let Ok(Token::DictStart) = parser.lexer().next_token()
            && let Ok(dict) = parser.parse_dict_body()
        {
            merge_trailer_keys(&mut trailer, &dict);
        }
    }
    trailer
}

impl FoundObjects {
    fn note(&mut self, id: ObjectId, dict: &Dictionary) {
        if dict.has_type(b"Catalog") {
            self.catalog.get_or_insert(id);
        } else if dict.has_type(b"Page") {
            self.pages.insert(id);
        }
    }
}

fn merge_trailer_keys(trailer: &mut Dictionary, from: &Dictionary) {
    for key in TRAILER_KEYS {
        if let Some(value) = from.get(key).filter(|value| !matches!(value, Object::Null)) {
            trailer.insert(key, value.clone());
        }
    }
}

fn fill_trailer_keys(trailer: &mut Dictionary, from: &Dictionary) {
    for key in TRAILER_KEYS {
        if trailer.get(key).is_none()
            && let Some(value) = from.get(key).filter(|value| !matches!(value, Object::Null))
        {
            trailer.insert(key, value.clone());
        }
    }
}

fn find_all<'a>(data: &'a [u8], needle: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    data.windows(needle.len()).enumerate().filter(move |(_, window)| *window == needle).map(|(position, _)| position)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::internal::core::error::Diagnostics;
    use crate::internal::core::limits::Limits;
    use crate::internal::core::syntax::object::ObjectId;

    fn rebuild(data: &[u8]) -> Xref {
        let source = Bytes::copy_from_slice(data);
        let limits = Limits::default();
        let diagnostics = Diagnostics::default();
        rebuild_xref(&ObjectReader { diagnostics: &diagnostics, limits: &limits, source: &source }).unwrap()
    }

    #[test]
    fn test_later_object_wins_and_endobj_is_not_a_header() {
        let data = b"%PDF-1.4\n1 0 obj <</Type /Catalog>> endobj\n2 0 obj (old) endobj\n2 0 obj (new) endobj\n";
        let xref = rebuild(data);
        let offset = data.windows(7).rposition(|w| w == b"2 0 obj").unwrap() as u64;
        assert_eq!(xref.entries[&2], XrefEntry::InFile(InFileEntry { generation: 0, offset }));
        assert_eq!(xref.entries.len(), 2);
    }

    #[test]
    fn test_copy_cut_short_keeps_the_one_before() {
        let data = b"%PDF-1.4\n1 0 obj <</Type /Catalog>> endobj\n2 0 obj (old) endobj\n2 0 obj\n<< /Type /Pa";
        let xref = rebuild(data);
        let offset = data.windows(7).position(|w| w == b"2 0 obj").unwrap() as u64;
        assert_eq!(xref.entries[&2], XrefEntry::InFile(InFileEntry { generation: 0, offset }));
    }

    #[test]
    fn test_root_found_from_catalog_when_no_trailer() {
        let xref = rebuild(b"%PDF-1.4\n4 0 obj <</Type /Catalog /Pages 5 0 R>> endobj\n");
        assert_eq!(xref.root(), Some(ObjectId::new(4, 0)));
        assert_eq!(xref.trailer.get(b"Size"), Some(&Object::Integer(5)));
    }

    #[test]
    fn test_trailers_merge_with_newer_keys_winning() {
        let xref = rebuild(b"1 0 obj 1 endobj trailer <</Root 1 0 R /Info 2 0 R>> trailer <</Root 3 0 R>>");
        assert_eq!(xref.root(), Some(ObjectId::new(3, 0)));
        assert!(xref.trailer.get(b"Info").is_some());
    }

    #[test]
    fn test_trailer_keys_win_over_an_xref_stream() {
        let xref = rebuild(
            b"1 0 obj <</Type /XRef /Root 4 0 R /Info 5 0 R>> stream\nendstream endobj trailer <</Root 3 0 R>>",
        );
        assert_eq!(xref.root(), Some(ObjectId::new(3, 0)));
        assert_eq!(xref.trailer.get(b"Info"), Some(&Object::Reference(ObjectId::new(5, 0))));
    }
}
