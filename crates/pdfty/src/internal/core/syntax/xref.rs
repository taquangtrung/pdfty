//! Cross-reference data: classic tables, cross-reference streams, and the
//! chain of sections linked by `/Prev` and `/XRefStm`.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use crate::internal::core::error::{Error, LimitKind, Result, StreamPastSize, XrefError};
use crate::internal::core::filter;
use crate::internal::core::limits::Limits;
use crate::internal::core::syntax::lexer::{Token, is_whitespace};
use crate::internal::core::syntax::object::{Dictionary, Object, ObjectId};
use crate::internal::core::syntax::parser::Parser;
use crate::internal::core::syntax::reader::ObjectReader;

// ========================================================================
// Constants
// ========================================================================

const STARTXREF: &[u8] = b"startxref";
const TAIL_WINDOW: usize = 2048;
/// The layout of a table entry: ten offset digits, a space, five
/// generation digits, a space, `n` or `f`, and two end-of-line bytes.
const TABLE_ENTRY_LEN: usize = 20;
const TABLE_KIND_AT: usize = 17;
const TABLE_OFFSET_DIGITS: usize = 10;
const DECIMAL_BASE: u64 = 10;
/// The table entry of object 0, the head of the free list.
const FREE_LIST_HEAD: &[u8] = b"0000000000 65535 f";
/// Room for the trailer after a table's entries.
const TRAILER_ALLOWANCE: usize = 4096;
/// A table that claims more entries than fit here still grows on demand.
const MAX_TABLE_WINDOW: usize = 64 * 1024 * 1024;
const XREF_STREAM_FIELDS: usize = 3;
const MAX_FIELD_WIDTH: usize = 8;

// ========================================================================
// Data Structures
// ========================================================================

/// The merged cross-reference data of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Xref {
    /// The entry for each object number; the newest section wins.
    pub entries: BTreeMap<u32, XrefEntry>,
    /// Pages a repair found when the catalog itself was lost, by number.
    pub orphan_pages: Vec<ObjectId>,
    /// The offset `startxref` points at, if the file has a usable one.
    pub startxref: Option<u64>,
    /// The newest trailer, with the keys of older trailers it lacks.
    pub trailer: Dictionary,
}

/// Where an object is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XrefEntry {
    /// Inside an object stream.
    Compressed(CompressedEntry),
    /// Not in use.
    Free,
    /// At a byte offset in the file.
    InFile(InFileEntry),
}

/// An object stored inside an object stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompressedEntry {
    /// Its index inside the object stream.
    pub index: u32,
    /// The object number of the object stream.
    pub stream: u32,
}

/// A run of object numbers in a cross-reference stream's `/Index`.
#[derive(Clone, Copy, Debug)]
struct Subsection {
    count: u32,
    first: u32,
}

/// An object stored at a byte offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InFileEntry {
    /// Its generation number.
    pub generation: u16,
    /// The offset of `n g obj`.
    pub offset: u64,
}

// ========================================================================
// Reading
// ========================================================================

/// Reads the cross-reference chain starting at the file's `startxref`.
pub(crate) fn read_xref(reader: &ObjectReader<'_>) -> Result<Xref> {
    let startxref = find_startxref(reader)?;
    let mut xref = Xref { startxref: Some(startxref), ..Xref::default() };
    let mut pending = vec![startxref];
    let mut visited = HashSet::new();
    // The largest /Size read so far: how many objects the file has.
    let mut known_size = 0;
    while let Some(offset) = pending.pop() {
        if !visited.insert(offset) {
            continue;
        }
        Limits::check(LimitKind::XrefChain, visited.len() as u64, u64::from(reader.limits.max_xref_chain))?;
        let trailer = read_section(reader, offset, &mut xref.entries, known_size)?;
        known_size = known_size.max(size_of(&trailer));
        // A hybrid file's /XRefStm is read before /Prev: it belongs to the same update.
        if let Some(prev) = offset_value(&trailer, b"Prev") {
            pending.push(prev);
        }
        if let Some(stream) = offset_value(&trailer, b"XRefStm") {
            pending.push(stream);
        }
        for (key, value) in trailer.iter() {
            if xref.trailer.get(key.as_bytes()).is_none() {
                xref.trailer.insert(key.clone(), value.clone());
            }
        }
    }
    for key in [b"Prev".as_slice(), b"XRefStm", b"Type", b"W", b"Index", b"Filter", b"DecodeParms", b"Length"] {
        xref.trailer.remove(key);
    }
    Ok(xref)
}

/// A section's `/Size`, or 0 without one.
fn size_of(trailer: &Dictionary) -> i64 {
    trailer.get(b"Size").and_then(|size| size.as_integer().ok()).unwrap_or(0)
}

fn offset_value(trailer: &Dictionary, key: &[u8]) -> Option<u64> {
    trailer.get(key).and_then(|value| value.as_integer().ok()).and_then(|value| u64::try_from(value).ok())
}

/// Finds the offset after the last `startxref`.
fn find_startxref(reader: &ObjectReader<'_>) -> Result<u64> {
    let size = reader.source.size();
    let start = size.saturating_sub(TAIL_WINDOW as u64);
    let tail = reader.source.read_at(start, TAIL_WINDOW)?;
    let position = tail
        .windows(STARTXREF.len())
        .rposition(|window| window == STARTXREF)
        .ok_or(Error::Xref(XrefError::NoStartxref))?;
    let after = position + STARTXREF.len();
    let mut parser = Parser::new(&tail[after..], start + after as u64, true, reader.limits);
    match parser.lexer().next_token()? {
        Token::Integer(offset) => u64::try_from(offset).map_err(|_| Error::Xref(XrefError::BadStartxref)),
        Token::ArrayEnd
        | Token::ArrayStart
        | Token::DictEnd
        | Token::DictStart
        | Token::Keyword(_)
        | Token::Name(_)
        | Token::Real(_)
        | Token::String(_) => Err(Error::Xref(XrefError::BadStartxref)),
    }
}

/// Reads one section at `offset`, adds the entries not already known, and
/// returns its trailer. `known_size` is the largest `/Size` of the newer
/// sections.
fn read_section(
    reader: &ObjectReader<'_>,
    offset: u64,
    entries: &mut BTreeMap<u32, XrefEntry>,
    known_size: i64,
) -> Result<Dictionary> {
    let table_entries = reader.with_window(offset, |parser| {
        let lexer = parser.lexer();
        lexer.skip_whitespace();
        if !lexer.remaining().starts_with(b"xref") {
            return Ok(None);
        }
        lexer.next_token()?;
        // The first subsection's count sizes the window, so a large table is
        // read once instead of in doubling windows.
        let _first = lexer.next_token()?;
        Ok(Some(match lexer.next_token()? {
            Token::Integer(count) => usize::try_from(count).unwrap_or(0),
            Token::ArrayEnd
            | Token::ArrayStart
            | Token::DictEnd
            | Token::DictStart
            | Token::Keyword(_)
            | Token::Name(_)
            | Token::Real(_)
            | Token::String(_) => 0,
        }))
    })?;
    if let Some(count) = table_entries {
        let estimate = count.saturating_mul(TABLE_ENTRY_LEN).saturating_add(TRAILER_ALLOWANCE).min(MAX_TABLE_WINDOW);
        reader.with_window_of(offset, estimate, |parser| read_table(parser, entries))
    } else {
        read_stream(reader, offset, entries, known_size)
    }
}

/// Reads a classic `xref` table and its trailer.
fn read_table(parser: &mut Parser<'_>, entries: &mut BTreeMap<u32, XrefEntry>) -> Result<Dictionary> {
    let mut found = BTreeMap::new();
    parser.lexer().next_token()?;
    loop {
        let offset = parser.lexer().offset();
        match parser.lexer().next_token()? {
            Token::Keyword(b"trailer") => break,
            Token::Integer(first) => {
                let Token::Integer(count) = parser.lexer().next_token()? else {
                    return Err(Error::syntax(offset, "a subsection count"));
                };
                let mut first = u32::try_from(first).map_err(|_| Error::syntax(offset, "an object number"))?;
                // Object 0's entry, the head of the free list, opening a
                // subsection said to start at 1: its writer numbered from 1
                // by mistake, and every entry belongs one object lower.
                parser.lexer().skip_whitespace();
                if first == 1 && parser.lexer().remaining().starts_with(FREE_LIST_HEAD) {
                    first = 0;
                }
                for number in (0..u32::try_from(count).unwrap_or(0)).map(|index| first.saturating_add(index)) {
                    let entry = read_table_entry(parser)?;
                    found.entry(number).or_insert(entry);
                }
            }
            Token::ArrayEnd
            | Token::ArrayStart
            | Token::DictEnd
            | Token::DictStart
            | Token::Keyword(_)
            | Token::Name(_)
            | Token::Real(_)
            | Token::String(_) => return Err(Error::syntax(offset, "an xref subsection or 'trailer'")),
        }
    }
    let Token::DictStart = parser.lexer().next_token()? else {
        return Err(Error::syntax(parser.lexer().offset(), "a trailer dictionary"));
    };
    let trailer = parser.parse_dict_body()?;
    for (number, entry) in found {
        entries.entry(number).or_insert(entry);
    }
    Ok(trailer)
}

/// Reads one entry, by its fixed 20-byte layout when it has it and by
/// tokens when a writer spaced it differently.
fn read_table_entry(parser: &mut Parser<'_>) -> Result<XrefEntry> {
    let lexer = parser.lexer();
    lexer.skip_whitespace();
    if let Some(entry) = fixed_table_entry(lexer.remaining()) {
        let after = lexer.position() + TABLE_ENTRY_LEN;
        lexer.set_position(after);
        return Ok(entry);
    }
    let offset = parser.lexer().offset();
    let (Token::Integer(position), Token::Integer(generation), Token::Keyword(kind)) =
        (parser.lexer().next_token()?, parser.lexer().next_token()?, parser.lexer().next_token()?)
    else {
        return Err(Error::syntax(offset, "an xref entry"));
    };
    match kind {
        b"n" => Ok(XrefEntry::InFile(InFileEntry {
            generation: u16::try_from(generation).unwrap_or(u16::MAX),
            offset: u64::try_from(position).map_err(|_| Error::syntax(offset, "an object offset"))?,
        })),
        b"f" => Ok(XrefEntry::Free),
        _ => Err(Error::syntax(offset, "'n' or 'f'")),
    }
}

/// An entry in the standard layout `oooooooooo ggggg n` followed by two
/// end-of-line bytes, or `None` if the bytes have another layout.
fn fixed_table_entry(bytes: &[u8]) -> Option<XrefEntry> {
    let entry = bytes.get(..TABLE_ENTRY_LEN)?;
    let digits = |range: Range<usize>| -> Option<u64> {
        entry[range].iter().try_fold(0_u64, |value, &byte| {
            byte.is_ascii_digit().then(|| value * DECIMAL_BASE + u64::from(byte - b'0'))
        })
    };
    let separated = entry[TABLE_OFFSET_DIGITS] == b' ' && entry[TABLE_KIND_AT - 1] == b' ';
    let ends_line = is_whitespace(entry[TABLE_ENTRY_LEN - 2]) && is_whitespace(entry[TABLE_ENTRY_LEN - 1]);
    if !separated || !ends_line {
        return None;
    }
    let offset = digits(0..TABLE_OFFSET_DIGITS)?;
    let generation = digits(TABLE_OFFSET_DIGITS + 1..TABLE_KIND_AT - 1)?;
    match entry[TABLE_KIND_AT] {
        b'n' => {
            Some(XrefEntry::InFile(InFileEntry { generation: u16::try_from(generation).unwrap_or(u16::MAX), offset }))
        }
        b'f' => Some(XrefEntry::Free),
        _ => None,
    }
}

/// Reads a cross-reference stream and returns its dictionary as the
/// trailer. `known_size` is the largest `/Size` of the newer sections.
fn read_stream(
    reader: &ObjectReader<'_>,
    offset: u64,
    entries: &mut BTreeMap<u32, XrefEntry>,
    known_size: i64,
) -> Result<Dictionary> {
    // A cross-reference stream's /Length must be direct.
    let indirect = reader.read_indirect(offset, &|_| None)?;
    let stream = indirect.object.as_stream()?;
    if !stream.dict.has_type(b"XRef") {
        return Err(Error::Xref(XrefError::NoXrefAt(offset)));
    }
    // A stream numbered past every /Size read cannot be among the file's
    // objects, which marks the file as broken: so the repair decides.
    let size = known_size.max(size_of(&stream.dict));
    if i64::from(indirect.id.number) >= size {
        return Err(Error::Xref(XrefError::StreamPastSize(StreamPastSize { number: indirect.id.number, size })));
    }
    let decoded = filter::decode(stream.data.clone(), &filter::filter_steps(&stream.dict)?, reader.limits)?;
    let widths = field_widths(&stream.dict)?;
    let row = widths.iter().sum::<usize>();
    let subsections = subsections(&stream.dict)?;
    let mut rows = decoded.data.chunks_exact(row.max(1));
    for Subsection { count, first } in subsections {
        for number in (0..count).map(|index| first.saturating_add(index)) {
            let Some(row) = rows.next() else { return Ok(stream.dict.clone()) };
            if let Some(entry) = decode_stream_entry(row, &widths) {
                entries.entry(number).or_insert(entry);
            }
        }
    }
    Ok(stream.dict.clone())
}

fn field_widths(dict: &Dictionary) -> Result<[usize; XREF_STREAM_FIELDS]> {
    let invalid = || Error::Xref(XrefError::BadWidths);
    let widths = dict.get(b"W").ok_or_else(invalid)?.as_array()?;
    let mut out = [0; XREF_STREAM_FIELDS];
    for (slot, width) in out.iter_mut().zip(widths) {
        *slot = usize::try_from(width.as_integer()?).map_err(|_| invalid())?;
        if *slot > MAX_FIELD_WIDTH {
            return Err(invalid());
        }
    }
    Ok(out)
}

/// The runs of `/Index`, or one run from 0 to `/Size`.
fn subsections(dict: &Dictionary) -> Result<Vec<Subsection>> {
    let to_u32 = |object: &Object| object.as_integer().map(|value| u32::try_from(value).unwrap_or(0));
    match dict.get(b"Index") {
        Some(index) => index
            .as_array()?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| Ok(Subsection { count: to_u32(&pair[1])?, first: to_u32(&pair[0])? }))
            .collect(),
        None => Ok(vec![Subsection { count: to_u32(dict.get(b"Size").unwrap_or(&Object::Integer(0)))?, first: 0 }]),
    }
}

fn decode_stream_entry(row: &[u8], widths: &[usize; XREF_STREAM_FIELDS]) -> Option<XrefEntry> {
    let mut fields = [0_u64; XREF_STREAM_FIELDS];
    let mut pos = 0;
    for (field, &width) in fields.iter_mut().zip(widths) {
        *field = row[pos..pos + width].iter().fold(0, |value, &byte| value << 8 | u64::from(byte));
        pos += width;
    }
    // A missing type field means type 1.
    let kind = if widths[0] == 0 { 1 } else { fields[0] };
    match kind {
        0 => Some(XrefEntry::Free),
        1 => Some(XrefEntry::InFile(InFileEntry {
            generation: u16::try_from(fields[2]).unwrap_or(u16::MAX),
            offset: fields[1],
        })),
        2 => Some(XrefEntry::Compressed(CompressedEntry {
            index: u32::try_from(fields[2]).ok()?,
            stream: u32::try_from(fields[1]).ok()?,
        })),
        // Unknown types are references to the null object.
        _ => None,
    }
}

// ========================================================================
// Xref
// ========================================================================

impl Xref {
    /// The id of the catalog, from the trailer's `/Root`.
    #[must_use]
    pub fn root(&self) -> Option<ObjectId> {
        self.trailer.get(b"Root").and_then(Object::as_reference)
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use miniz_oxide::deflate::compress_to_vec_zlib;

    use super::*;
    use crate::internal::core::error::Diagnostics;

    fn read(data: &[u8]) -> Result<Xref> {
        let source = Bytes::copy_from_slice(data);
        let limits = Limits::default();
        let diagnostics = Diagnostics::default();
        read_xref(&ObjectReader { diagnostics: &diagnostics, limits: &limits, source: &source })
    }

    #[test]
    fn test_newest_section_wins_through_prev_chain() {
        let mut file = b"%PDF-1.4\n".to_vec();
        let first = file.len();
        file.extend(
            b"xref\n0 2\n0000000000 65535 f \n0000000100 00000 n \ntrailer <</Size 2 /Root 1 0 R /Info 9 0 R>>\n",
        );
        let second = file.len();
        file.extend(format!("xref\n1 1\n0000000200 00000 n \ntrailer <</Size 2 /Root 1 0 R /Prev {first}>>\n").bytes());
        file.extend(format!("startxref\n{second}\n%%EOF\n").bytes());
        let xref = read(&file).unwrap();
        assert_eq!(xref.entries[&1], XrefEntry::InFile(InFileEntry { generation: 0, offset: 200 }));
        assert_eq!(xref.entries[&0], XrefEntry::Free);
        // Keys only in the older trailer are kept; /Prev is not.
        assert!(xref.trailer.get(b"Info").is_some());
        assert!(xref.trailer.get(b"Prev").is_none());
    }

    #[test]
    fn test_subsection_numbered_from_one_by_mistake_starts_at_zero() {
        let mut file = b"%PDF-1.4\n".to_vec();
        let start = file.len();
        file.extend(b"xref\n1 3\n0000000000 65535 f \n0000000100 00000 n \n0000000200 00000 n \n");
        file.extend(format!("trailer <</Size 3 /Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n").bytes());
        let xref = read(&file).unwrap();
        assert_eq!(xref.entries[&0], XrefEntry::Free);
        assert_eq!(xref.entries[&1], XrefEntry::InFile(InFileEntry { generation: 0, offset: 100 }));
        assert_eq!(xref.entries[&2], XrefEntry::InFile(InFileEntry { generation: 0, offset: 200 }));
        assert!(!xref.entries.contains_key(&3));
    }

    #[test]
    fn test_prev_cycle_does_not_hang() {
        let mut file = b"%PDF-1.4\n".to_vec();
        let start = file.len();
        file.extend(format!("xref\n0 1\n0000000000 65535 f \ntrailer <</Size 1 /Prev {start}>>\n").bytes());
        file.extend(format!("startxref\n{start}\n%%EOF").bytes());
        assert!(read(&file).is_ok());
    }

    #[test]
    fn test_xref_stream_with_index_and_compressed_entries() {
        // Rows of widths 1, 2, 1: object 3 at offset 0x0102, object 4 in stream 7 at index 5.
        let rows = [1, 0x01, 0x02, 0, 2, 0x00, 0x07, 5];
        let packed = compress_to_vec_zlib(&rows, 6);
        let mut file = b"%PDF-1.5\n".to_vec();
        let start = file.len();
        file.extend(
            format!(
                "9 0 obj <</Type /XRef /Size 10 /W [1 2 1] /Index [3 2] /Filter /FlateDecode /Length {} /Root 1 0 R>> stream\n",
                packed.len()
            )
            .bytes(),
        );
        file.extend(&packed);
        file.extend(format!("\nendstream endobj\nstartxref\n{start}\n%%EOF").bytes());
        let xref = read(&file).unwrap();
        assert_eq!(xref.entries[&3], XrefEntry::InFile(InFileEntry { generation: 0, offset: 0x0102 }));
        assert_eq!(xref.entries[&4], XrefEntry::Compressed(CompressedEntry { index: 5, stream: 7 }));
        assert_eq!(xref.root(), Some(ObjectId::new(1, 0)));
        assert!(xref.trailer.get(b"W").is_none());
    }

    #[test]
    fn test_xref_stream_numbered_past_its_size_is_rejected() {
        let rows = [0, 0, 0, 0];
        let stream = |number: u32, size: u32| {
            let mut file = b"%PDF-1.5\n".to_vec();
            let start = file.len();
            file.extend(
                format!(
                    "{number} 0 obj <</Type /XRef /Size {size} /W [1 2 1] /Index [0 1] /Length 4 /Root 1 0 R>> stream\n"
                )
                .bytes(),
            );
            file.extend(&rows);
            file.extend(format!("\nendstream endobj\nstartxref\n{start}\n%%EOF").bytes());
            file
        };
        assert!(read(&stream(5, 5)).is_err());
        assert!(read(&stream(4, 5)).is_ok());
        // A newer section's larger /Size covers it, as in a linearized file.
        let mut file = stream(5, 5);
        let older = file.iter().position(|&byte| byte == b'\n').unwrap() + 1;
        let newer = file.len();
        file.extend(format!("xref\n0 1\n0000000000 65535 f \ntrailer <</Size 9 /Root 1 0 R /Prev {older}>>\n").bytes());
        file.extend(format!("startxref\n{newer}\n%%EOF").bytes());
        assert!(read(&file).is_ok());
    }
}
