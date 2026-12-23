//! Adobe's predefined CJK CMaps, bundled by the `cjk-cmaps` feature: the
//! CMaps a Type 0 font names in `/Encoding`, and each character
//! collection's map from CIDs to Unicode.
//!
//! `cmaps/pack_cmaps.py` writes the bundle, and says how it is laid out.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use miniz_oxide::inflate::decompress_to_vec_zlib;

use crate::internal::content::font::cmap::{CMap, CidRange, CodeRange};

// ========================================================================
// Constants
// ========================================================================

/// The CMaps, packed.
static BUNDLE: &[u8] = include_bytes!("../../../../cmaps/cmaps.bin");

/// What every name of a map from CIDs to Unicode ends with.
const TO_UNICODE_SUFFIX: &str = "-UCS2";

/// The code lengths a CMap has a section for, in order.
const CODE_LENS: [u8; 4] = [1, 2, 3, 4];

/// The bits of a number each byte of the bundle holds.
const VARINT_BITS: u32 = 7;

// ========================================================================
// Data Structures
// ========================================================================

/// The text of a character collection's CIDs.
#[derive(Debug, Default)]
pub(crate) struct CollectionTexts {
    texts: HashMap<u32, String>,
}

/// One CMap in the bundle.
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// The name of the CMap whose mappings lie under this one's.
    base: Option<&'static str>,
    /// Its mappings, compressed.
    data: &'static [u8],
}

/// Reads the bundle's numbers.
struct Reader<'a> {
    rest: &'a [u8],
}

/// A CMap's own mappings, without its base's.
#[derive(Debug, Default)]
struct Mappings {
    codespaces: Vec<CodeRange>,
    ranges: Vec<CidRange>,
    /// Each CID whose text is more than one UTF-16 unit, and the units.
    texts: Vec<(u32, Vec<u16>)>,
}

// ========================================================================
// Loading
// ========================================================================

/// The predefined CMap `name`, with the CMaps it uses under its own
/// mappings, if it is bundled. Each is read once a process, as a big one
/// takes far longer to read than to copy.
pub(crate) fn load(name: &[u8]) -> Option<CMap> {
    static READ: LazyLock<Mutex<HashMap<&'static str, CMap>>> = LazyLock::new(Mutex::default);
    let (&name, _) = std::str::from_utf8(name).ok().and_then(|name| ENTRIES.get_key_value(name))?;
    if name.ends_with(TO_UNICODE_SUFFIX) && name.starts_with("Adobe-") {
        return None;
    }
    if let Some(cmap) = READ.lock().unwrap_or_else(PoisonError::into_inner).get(name) {
        return Some(cmap.clone());
    }
    let mut chain = Vec::new();
    let mut next = Some(name);
    // Every base is another CMap of the bundle, so the chain is short.
    while let Some(entry) = next.and_then(|name| ENTRIES.get(name)) {
        chain.push(entry.read()?);
        next = entry.base;
    }
    let mut cmap = CMap::default();
    cmap.vertical = name == "V" || name.ends_with("-V");
    // The base first, so the CMap's own mappings replace its.
    for mappings in chain.into_iter().rev() {
        cmap.add(&mappings.codespaces, &mappings.ranges);
    }
    READ.lock().unwrap_or_else(PoisonError::into_inner).insert(name, cmap.clone());
    Some(cmap)
}

/// The text of the CIDs of the collection with `/Ordering` `ordering`, if
/// it is bundled; read once a process.
pub(crate) fn collection_texts(ordering: &[u8]) -> Option<&'static CollectionTexts> {
    static CNS1: LazyLock<CollectionTexts> = LazyLock::new(|| CollectionTexts::read("Adobe-CNS1-UCS2"));
    static GB1: LazyLock<CollectionTexts> = LazyLock::new(|| CollectionTexts::read("Adobe-GB1-UCS2"));
    static JAPAN1: LazyLock<CollectionTexts> = LazyLock::new(|| CollectionTexts::read("Adobe-Japan1-UCS2"));
    static KOREA1: LazyLock<CollectionTexts> = LazyLock::new(|| CollectionTexts::read("Adobe-Korea1-UCS2"));
    match ordering {
        b"CNS1" => Some(&CNS1),
        b"GB1" => Some(&GB1),
        b"Japan1" => Some(&JAPAN1),
        b"Korea1" => Some(&KOREA1),
        _ => None,
    }
}

/// The bundle's CMaps by name.
static ENTRIES: LazyLock<HashMap<&'static str, Entry>> =
    LazyLock::new(|| Reader { rest: BUNDLE }.entries().unwrap_or_default());

impl Entry {
    fn read(&self) -> Option<Mappings> {
        Reader { rest: &decompress_to_vec_zlib(self.data).ok()? }.mappings()
    }
}

// ========================================================================
// CollectionTexts
// ========================================================================

impl CollectionTexts {
    fn read(name: &str) -> Self {
        let Some(mappings) = ENTRIES.get(name).and_then(Entry::read) else { return Self::default() };
        let mut texts = HashMap::new();
        for range in mappings.ranges {
            for (cid, unit) in (range.low..=range.high).zip(range.first_cid..) {
                // The replacement character stands where a CID has no text.
                if let Some(text) = char::from_u32(unit).filter(|&text| text != char::REPLACEMENT_CHARACTER) {
                    texts.insert(cid, String::from(text));
                }
            }
        }
        for (cid, units) in mappings.texts {
            texts.insert(cid, String::from_utf16_lossy(&units));
        }
        Self { texts }
    }

    /// The text of `cid`, if the collection gives it one.
    pub(crate) fn get(&self, cid: u32) -> Option<&str> {
        self.texts.get(&cid).map(String::as_str)
    }
}

// ========================================================================
// Reader
// ========================================================================

impl<'a> Reader<'a> {
    fn number(&mut self) -> Option<u32> {
        let mut value = 0_u32;
        for shift in (0..u32::BITS).step_by(VARINT_BITS as usize) {
            let (&byte, rest) = self.rest.split_first()?;
            self.rest = rest;
            value |= u32::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn count(&mut self) -> Option<usize> {
        usize::try_from(self.number()?).ok()
    }

    fn numbers(&mut self, count: usize) -> Option<Vec<u32>> {
        (0..count).map(|_| self.number()).collect()
    }

    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.rest.split_at_checked(count)?;
        self.rest = rest;
        Some(bytes)
    }

    fn mappings(&mut self) -> Option<Mappings> {
        let mut mappings = Mappings::default();
        for _ in 0..self.count()? {
            let (len, low, high) = (u8::try_from(self.number()?).ok()?, self.number()?, self.number()?);
            mappings.codespaces.push(CodeRange { high, len, low });
        }
        for len in CODE_LENS {
            let count = self.count()?;
            let (gaps, widths, steps) = (self.numbers(count)?, self.numbers(count)?, self.numbers(count)?);
            let (mut next_code, mut next_cid) = (0_u32, 0_u32);
            for ((gap, width), step) in gaps.into_iter().zip(widths).zip(steps) {
                let low = next_code.wrapping_add(gap);
                let high = low.wrapping_add(width);
                // Zigzag: the lowest bit is the sign.
                let first_cid = next_cid.wrapping_add((step >> 1) ^ (step & 1).wrapping_neg());
                mappings.ranges.push(CidRange { first_cid, high, len, low });
                next_code = high.wrapping_add(1);
                next_cid = first_cid.wrapping_add(width).wrapping_add(1);
            }
        }
        let mut cid = 0_u32;
        for _ in 0..self.count()? {
            cid = cid.wrapping_add(self.number()?);
            let count = self.count()?;
            let units = self.numbers(count)?.into_iter().map(|unit| u16::try_from(unit).ok()).collect::<Option<_>>()?;
            mappings.texts.push((cid, units));
        }
        Some(mappings)
    }
}

impl Reader<'static> {
    fn entries(&mut self) -> Option<HashMap<&'static str, Entry>> {
        let mut directory = Vec::new();
        for _ in 0..self.count()? {
            let name_len = self.count()?;
            let name = std::str::from_utf8(self.bytes(name_len)?).ok()?;
            directory.push((name, self.count()?, self.count()?));
        }
        let names: Vec<&'static str> = directory.iter().map(|&(name, ..)| name).collect();
        directory
            .into_iter()
            .map(|(name, base, data_len)| {
                let base = base.checked_sub(1).and_then(|base| names.get(base)).copied();
                Some((name, Entry { base, data: self.bytes(data_len)? }))
            })
            .collect()
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::content::font::cmap::Code;

    #[test]
    fn test_every_bundled_cmap_is_read_whole() {
        assert_eq!(ENTRIES.len(), 63);
        for (name, entry) in ENTRIES.iter() {
            let data = decompress_to_vec_zlib(entry.data).unwrap();
            let mut reader = Reader { rest: &data };
            let mappings = reader.mappings().unwrap();
            assert!(reader.rest.is_empty(), "{name} has data left over");
            assert!(mappings.ranges.iter().all(|range| range.low <= range.high), "{name} has a reversed range");
        }
    }

    #[test]
    fn test_collections_give_their_cids_text() {
        let japan = collection_texts(b"Japan1").unwrap();
        assert_eq!(japan.get(34), Some("A"));
        assert_eq!(japan.get(1125), Some("\u{4E9C}"));
        // CID 0 is `.notdef`, which the file maps to U+FFFD.
        assert_eq!(japan.get(0), None);
        assert!(collection_texts(b"Identity").is_none());
    }

    #[test]
    fn test_utf16_cmap_reads_surrogate_pairs_as_one_code() {
        let cmap = load(b"UniJIS-UTF16-H").unwrap();
        // U+20089 as a surrogate pair.
        let code = cmap.next_code(&[0xD8, 0x40, 0xDC, 0x89]);
        assert_eq!(code, Code { len: 4, value: 0xD840_DC89 });
        assert_ne!(cmap.cid(code), 0);
    }
}
