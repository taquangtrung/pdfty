//! CMaps: how a Type 0 font splits a string into codes and maps each code
//! to a CID; and `/ToUnicode` maps, which give each code its text.
//!
//! The Identity CMaps are built in. With the `cjk-cmaps` feature, so are
//! Adobe's predefined CJK CMaps; without it, only the printable ASCII part
//! of the CJK collections' Unicode CMaps is, and other predefined names
//! fall back to Identity, which places text right but may pick wrong
//! glyphs.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::ops::RangeInclusive;

use crate::internal::core::error::Result;
use crate::internal::core::limits::Limits;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::Object;
use crate::internal::core::syntax::content::{ContentLexer, ContentToken};

#[cfg(feature = "cjk-cmaps")]
use crate::internal::content::font::predefined;
use crate::internal::content::stream::decode_counted;

// ========================================================================
// Constants
// ========================================================================

/// The longest code a CMap may define.
const MAX_CODE_LEN: usize = 4;

/// How deep `usecmap` may chain.
const MAX_USECMAP_DEPTH: usize = 8;

/// The most codes one `/ToUnicode` range may fill, so a range written
/// over the whole code space costs no more than a real one.
const MAX_TO_UNICODE_RANGE: u32 = 1 << 16;

/// The most codes a `/ToUnicode` map holds in all, so many ranges over
/// distinct codes cannot expand a small stream into a huge map. Twice the
/// two-byte code space, which no real font fills.
const MAX_TO_UNICODE_CODES: usize = 1 << 17;

/// The `/WMode` that writes top to bottom.
const VERTICAL_MODE: i64 = 1;

/// The printable ASCII characters, which every Adobe CJK collection (CNS1,
/// GB1, Japan1, Korea1) holds as its proportional Latin glyphs, in order
/// from [`FIRST_LATIN_CID`]. Japan1 is JIS-Roman there, so its backslash
/// and tilde are a yen sign and an overline.
pub(crate) const COLLECTION_LATIN_CHARS: RangeInclusive<u32> = 0x20..=0x7E;

/// The CID of the first of [`COLLECTION_LATIN_CHARS`].
pub(crate) const FIRST_LATIN_CID: u32 = 1;

/// How the CJK collections' Unicode CMaps end: two-byte codes that are
/// UTF-16, written across or down. The half-width ones (`-HW-H`) are not
/// among them, as they map ASCII to other CIDs.
const UNICODE_CMAP_SUFFIXES: [&[u8]; 4] = [b"-UCS2-H", b"-UCS2-V", b"-UTF16-H", b"-UTF16-V"];

// ========================================================================
// Data Structures
// ========================================================================

/// A CMap that maps character codes to CIDs.
#[derive(Clone, Debug, Default)]
pub(crate) struct CMap {
    /// Code ranges by byte length, which say how long each code is.
    codespaces: CodeSpace,
    /// Codes mapped to CIDs, a range at a time; a code in none maps to 0.
    ranges: CidSpans,
    /// Whether text runs top to bottom.
    pub(crate) vertical: bool,
}

/// One code in a string; codes order by length, then value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Code {
    /// How many bytes the code took.
    pub len: u8,
    /// The code's bytes as a big-endian number.
    pub value: u32,
}

/// The code ranges of a CMap, merged where they overlap, so finding the
/// one a code falls in costs a lookup, not a pass over every range.
#[derive(Clone, Debug, Default)]
struct CodeSpace {
    /// Each range's highest code, by its lowest.
    ranges: BTreeMap<Code, u32>,
}

/// A CMap's codes mapped to CIDs, as spans that never overlap: a mapping
/// replaces the parts of earlier ones it covers, so the last mapping of a
/// code wins, and finding it costs a lookup, not a pass over every range.
#[derive(Clone, Debug, Default)]
struct CidSpans {
    /// Each span by its lowest code.
    spans: BTreeMap<Code, CidSpan>,
}

/// Codes from a span's lowest to `high` map to CIDs from `first_cid`.
#[derive(Clone, Copy, Debug)]
struct CidSpan {
    first_cid: u32,
    high: u32,
}

/// Codes `low..=high` of `len` bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CodeRange {
    pub(crate) high: u32,
    pub(crate) len: u8,
    pub(crate) low: u32,
}

/// Codes `low..=high` of `len` bytes map to CIDs from `first_cid`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CidRange {
    pub(crate) first_cid: u32,
    pub(crate) high: u32,
    pub(crate) len: u8,
    pub(crate) low: u32,
}

// ========================================================================
// CMap
// ========================================================================

impl CMap {
    /// Identity-H or Identity-V: two-byte codes that are their own CIDs.
    pub(crate) fn identity(vertical: bool) -> Self {
        let all = |len| CodeRange { high: u32::from(u16::MAX), len, low: 0 };
        let mut cmap = Self { vertical, ..Self::default() };
        cmap.codespaces.insert(all(2));
        cmap.ranges.insert(CidRange { first_cid: 0, high: u32::from(u16::MAX), len: 2, low: 0 });
        cmap
    }

    /// The CMap a Type 0 font's `/Encoding` names or embeds; the bytes
    /// decoded are added to `decoded`.
    pub(crate) fn read(store: &Store, encoding: &Object, decoded: &Cell<usize>) -> Result<Self> {
        Self::read_nested(store, encoding, decoded, 0)
    }

    fn read_nested(store: &Store, encoding: &Object, decoded: &Cell<usize>, depth: usize) -> Result<Self> {
        let encoding = store.resolve(encoding)?;
        match &*encoding {
            Object::Name(name) => Ok(Self::predefined(name.as_bytes())),
            Object::Stream(stream) => {
                let data = decode_counted(store, stream, decoded)?;
                let mut cmap = match store.get_key(&stream.dict, b"UseCMap")? {
                    Some(parent) if depth < MAX_USECMAP_DEPTH => Self::read_nested(store, &parent, decoded, depth + 1)?,
                    Some(_) | None => Self::default(),
                };
                cmap.parse(&data, store.limits());
                let mode = store.get_key(&stream.dict, b"WMode")?.and_then(|mode| mode.as_integer().ok());
                cmap.vertical |= mode == Some(VERTICAL_MODE);
                if cmap.codespaces.is_empty() {
                    cmap.codespaces = Self::identity(false).codespaces;
                }
                Ok(cmap)
            }
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Dictionary(_)
            | Object::Integer(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::String(_) => Ok(Self::identity(false)),
        }
    }

    /// A CMap known by name; a name ending in `-V` writes vertically. A
    /// bundled CMap is read whole. Otherwise, of a collection's Unicode
    /// CMap only [`COLLECTION_LATIN_CHARS`] is built in, and other codes
    /// map to CID 0; any other name is Identity.
    fn predefined(name: &[u8]) -> Self {
        #[cfg(feature = "cjk-cmaps")]
        if let Some(cmap) = predefined::load(name) {
            return cmap;
        }
        let vertical = name.ends_with(b"-V");
        if !is_unicode_cmap(name) {
            return Self::identity(vertical);
        }
        let mut cmap = Self { vertical, ..Self::default() };
        cmap.codespaces.insert(CodeRange { high: u32::from(u16::MAX), len: 2, low: 0 });
        let (low, high) = (*COLLECTION_LATIN_CHARS.start(), *COLLECTION_LATIN_CHARS.end());
        cmap.ranges.insert(CidRange { first_cid: FIRST_LATIN_CID, high, len: 2, low });
        cmap
    }

    /// Adds code ranges and CID mappings, over whatever earlier mappings of
    /// their codes said.
    #[cfg(feature = "cjk-cmaps")]
    pub(crate) fn add(&mut self, codespaces: &[CodeRange], ranges: &[CidRange]) {
        for &codespace in codespaces {
            self.codespaces.insert(codespace);
        }
        for &range in ranges {
            self.ranges.insert(range);
        }
    }

    /// Reads the code space and CID mappings of a CMap program.
    fn parse(&mut self, data: &[u8], limits: &Limits) {
        let mut operands: Vec<Object> = Vec::new();
        for token in ContentLexer::new(data, limits) {
            match token {
                Ok(ContentToken::Operand(object)) => operands.push(object),
                Ok(ContentToken::Operator(operator)) => {
                    match operator {
                        b"endcodespacerange" => {
                            for pair in operands.as_chunks::<2>().0 {
                                if let Some((low, high, len)) = code_bounds(&pair[0], &pair[1]) {
                                    self.codespaces.insert(CodeRange { high, len, low });
                                }
                            }
                        }
                        b"endcidrange" => {
                            for triple in operands.as_chunks::<3>().0 {
                                let cid = triple[2].as_integer().ok().and_then(|cid| u32::try_from(cid).ok());
                                if let (Some((low, high, len)), Some(first_cid)) =
                                    (code_bounds(&triple[0], &triple[1]), cid)
                                {
                                    self.ranges.insert(CidRange { first_cid, high, len, low });
                                }
                            }
                        }
                        b"endcidchar" => {
                            for pair in operands.as_chunks::<2>().0 {
                                let cid = pair[1].as_integer().ok().and_then(|cid| u32::try_from(cid).ok());
                                if let (Some((code, _, len)), Some(first_cid)) = (code_bounds(&pair[0], &pair[0]), cid)
                                {
                                    self.ranges.insert(CidRange { first_cid, high: code, len, low: code });
                                }
                            }
                        }
                        // A ToUnicode section in an encoding: each lone
                        // two-byte destination is read as a CID.
                        b"endbfchar" => {
                            for pair in operands.as_chunks::<2>().0 {
                                if let (Some((code, _, len)), Some(first_cid)) =
                                    (code_bounds(&pair[0], &pair[0]), single_cid(&pair[1]))
                                {
                                    self.ranges.insert(CidRange { first_cid, high: code, len, low: code });
                                }
                            }
                        }
                        b"endbfrange" => {
                            for triple in operands.as_chunks::<3>().0 {
                                let Some((low, high, len)) = code_bounds(&triple[0], &triple[1]) else { continue };
                                if let Object::Array(cids) = &triple[2] {
                                    for (code, cid) in (low..=high).zip(cids) {
                                        if let Some(first_cid) = single_cid(cid) {
                                            self.ranges.insert(CidRange { first_cid, high: code, len, low: code });
                                        }
                                    }
                                } else if let Some(first_cid) = single_cid(&triple[2]) {
                                    self.ranges.insert(CidRange { first_cid, high, len, low });
                                }
                            }
                        }
                        b"usecmap" => {
                            if let Some(Object::Name(name)) = operands.last() {
                                let parent = Self::predefined(name.as_bytes());
                                self.codespaces.extend(&parent.codespaces);
                                self.ranges.extend(&parent.ranges);
                            }
                        }
                        _ => {}
                    }
                    operands.clear();
                }
                Ok(ContentToken::InlineImage(_)) | Err(_) => operands.clear(),
            }
        }
    }

    /// The code at the start of `bytes`, which must not be empty. Bytes
    /// that start no code take the shortest length that has a range.
    pub(crate) fn next_code(&self, bytes: &[u8]) -> Code {
        let value_of = |len: usize| bytes[..len].iter().fold(0u32, |value, &byte| value << 8 | u32::from(byte));
        for len in 1..=MAX_CODE_LEN.min(bytes.len()) {
            let value = value_of(len);
            #[expect(clippy::cast_possible_truncation, reason = "at most four bytes")]
            let code = Code { len: len as u8, value };
            if self.codespaces.contains(code) {
                return code;
            }
        }
        let len = self.codespaces.shortest_len().map_or(1, usize::from).min(bytes.len());
        #[expect(clippy::cast_possible_truncation, reason = "at most four bytes")]
        Code { len: len as u8, value: value_of(len) }
    }

    /// The CID of `code`; later mappings win, as a CMap's own entries
    /// override those it uses.
    pub(crate) fn cid(&self, code: Code) -> u32 {
        self.ranges.cid(code)
    }
}

// ========================================================================
// CidSpans
// ========================================================================

impl CidSpans {
    /// Maps `range`, over whatever earlier mappings of its codes said.
    fn insert(&mut self, range: CidRange) {
        let (low, high) = (Code { len: range.len, value: range.low }, Code { len: range.len, value: range.high });
        let before = self
            .spans
            .range(..low)
            .next_back()
            .filter(|(start, span)| start.len == range.len && span.high >= range.low);
        let covered: Vec<(Code, CidSpan)> =
            before.into_iter().chain(self.spans.range(low..=high)).map(|(&start, &span)| (start, span)).collect();
        for (start, span) in covered {
            self.spans.remove(&start);
            if start.value < range.low {
                self.spans.insert(start, CidSpan { first_cid: span.first_cid, high: range.low - 1 });
            }
            if span.high > range.high {
                let after = range.high + 1;
                let first_cid = span.first_cid.saturating_add(after - start.value);
                self.spans.insert(Code { len: range.len, value: after }, CidSpan { first_cid, high: span.high });
            }
        }
        self.spans.insert(low, CidSpan { first_cid: range.first_cid, high: range.high });
    }

    /// Maps every span of `other`, over what this map said of its codes.
    fn extend(&mut self, other: &Self) {
        for (start, span) in &other.spans {
            self.insert(CidRange { first_cid: span.first_cid, high: span.high, len: start.len, low: start.value });
        }
    }

    /// The CID of `code`, or 0 if no mapping covers it.
    fn cid(&self, code: Code) -> u32 {
        self.spans
            .range(..=code)
            .next_back()
            .filter(|(start, span)| start.len == code.len && span.high >= code.value)
            .map_or(0, |(start, span)| span.first_cid.saturating_add(code.value - start.value))
    }
}

// ========================================================================
// CodeSpace
// ========================================================================

impl CodeSpace {
    /// Adds `range`, merged with the ranges it overlaps.
    fn insert(&mut self, range: CodeRange) {
        let (mut low, mut high) = (range.low, range.high);
        let start = Code { len: range.len, value: range.low };
        let before = self.ranges.range(..start).next_back().filter(|(code, end)| code.len == range.len && **end >= low);
        let end = Code { len: range.len, value: range.high };
        let covered: Vec<(Code, u32)> =
            before.into_iter().chain(self.ranges.range(start..=end)).map(|(&code, &end)| (code, end)).collect();
        for (code, end) in covered {
            self.ranges.remove(&code);
            low = low.min(code.value);
            high = high.max(end);
        }
        self.ranges.insert(Code { len: range.len, value: low }, high);
    }

    /// Adds every range of `other`.
    fn extend(&mut self, other: &Self) {
        for (code, &high) in &other.ranges {
            self.insert(CodeRange { high, len: code.len, low: code.value });
        }
    }

    /// Whether `code` lies in a range of its length.
    fn contains(&self, code: Code) -> bool {
        self.ranges.range(..=code).next_back().is_some_and(|(start, &high)| start.len == code.len && high >= code.value)
    }

    /// The length of the shortest codes the space has, if it has any.
    fn shortest_len(&self) -> Option<u8> {
        self.ranges.keys().next().map(|code| code.len)
    }

    fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
}

/// What a `/ToUnicode` CMap says: the text of each code.
#[derive(Clone, Debug, Default)]
pub(crate) struct ToUnicode {
    /// The text of each code mapped; a later mapping wins.
    texts: HashMap<Code, String>,
}

impl ToUnicode {
    /// Reads the `bfchar` and `bfrange` sections of a ToUnicode program.
    pub(crate) fn parse(data: &[u8], limits: &Limits) -> Self {
        let mut map = Self::default();
        let mut operands: Vec<Object> = Vec::new();
        for token in ContentLexer::new(data, limits) {
            match token {
                Ok(ContentToken::Operand(object)) => operands.push(object),
                Ok(ContentToken::Operator(operator)) => {
                    match operator {
                        b"endbfchar" => {
                            for pair in operands.as_chunks::<2>().0 {
                                if let (Some((code, _, len)), Some(units)) =
                                    (code_bounds(&pair[0], &pair[0]), units(&pair[1]))
                                {
                                    map.set(Code { len, value: code }, text_of(&units));
                                }
                            }
                        }
                        b"endbfrange" => {
                            for triple in operands.as_chunks::<3>().0 {
                                let Some((low, high, len)) = code_bounds(&triple[0], &triple[1]) else { continue };
                                if let Object::Array(texts) = &triple[2] {
                                    for (code, value) in (low..=high).zip(texts) {
                                        if let Some(value) = units(value) {
                                            map.set(Code { len, value: code }, text_of(&value));
                                        }
                                    }
                                } else if let Some(value) = units(&triple[2]) {
                                    map.insert_range(low, high, len, &value);
                                }
                            }
                        }
                        _ => {}
                    }
                    operands.clear();
                }
                Ok(ContentToken::InlineImage(_)) | Err(_) => operands.clear(),
            }
        }
        map
    }

    /// The text of `code`, if the map gives it one.
    pub(crate) fn get(&self, code: Code) -> Option<&str> {
        self.texts.get(&code).map(String::as_str)
    }

    /// Maps `low..=high` to a `bfrange` destination: one unit is the
    /// first code's, and each next code's one more, as `bfrange` means; a
    /// longer text is the first code's alone. A range is cut at
    /// [`MAX_TO_UNICODE_RANGE`] codes.
    fn insert_range(&mut self, low: u32, high: u32, len: u8, value: &[u16]) {
        let Some([unit]) = <&[u16; 1]>::try_from(value).ok().copied() else {
            self.set(Code { len, value: low }, text_of(value));
            return;
        };
        let most = usize::try_from(MAX_TO_UNICODE_RANGE).unwrap_or(usize::MAX);
        for (step, code) in (low..=high).enumerate().take(most) {
            let Ok(step) = u32::try_from(step) else { break };
            let Ok(next) = u16::try_from(u32::from(unit) + step) else { break };
            self.set(Code { len, value: code }, text_of(&[next]));
        }
    }

    /// Maps `code` to `text`; a code not mapped before is dropped once the
    /// map holds [`MAX_TO_UNICODE_CODES`].
    fn set(&mut self, code: Code, text: String) {
        if self.texts.len() < MAX_TO_UNICODE_CODES || self.texts.contains_key(&code) {
            self.texts.insert(code, text);
        }
    }
}

/// The UTF-16BE units a `bfchar` or `bfrange` destination writes, if it
/// is a string.
fn units(destination: &Object) -> Option<Vec<u16>> {
    let Object::String(string) = destination else { return None };
    Some(string.bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_be_bytes(*pair)).collect())
}

/// The text of UTF-16BE `units`, with a replacement where a unit is not
/// a character.
fn text_of(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied()).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
}

/// The CID a `bfchar` or `bfrange` destination names, if it is one
/// two-byte value.
fn single_cid(destination: &Object) -> Option<u32> {
    let Object::String(string) = destination else { return None };
    let &[high, low] = &string.bytes[..] else { return None };
    Some(u32::from(u16::from_be_bytes([high, low])))
}

/// The bounds of a code range written as two strings of equal length.
fn code_bounds(low: &Object, high: &Object) -> Option<(u32, u32, u8)> {
    let (Object::String(low), Object::String(high)) = (low, high) else { return None };
    let len = low.bytes.len();
    if len == 0 || len > MAX_CODE_LEN || high.bytes.len() != len {
        return None;
    }
    let value = |bytes: &[u8]| bytes.iter().fold(0u32, |value, &byte| value << 8 | u32::from(byte));
    let (low, high) = (value(&low.bytes), value(&high.bytes));
    #[expect(clippy::cast_possible_truncation, reason = "at most four bytes")]
    (low <= high).then_some((low, high, len as u8))
}

/// Whether `name` is one of the CJK collections' Unicode CMaps, such as
/// `UniGB-UCS2-H` or `UniJIS-UTF16-V`.
pub(crate) fn is_unicode_cmap(name: &[u8]) -> bool {
    name.starts_with(b"Uni") && UNICODE_CMAP_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn test_to_unicode_reads_chars_and_ranges() {
        let program = b"
            2 beginbfchar <0041> <0061> <0042> <0062006C006F0067> endbfchar
            1 beginbfrange <0061> <0063> <0041> endbfrange
            1 beginbfrange <0100> <0102> [<0061> <00620063> <0064>] endbfrange
        ";
        let map = ToUnicode::parse(program, &Limits::default());
        let text = |value| map.get(Code { len: 2, value });
        assert_eq!(text(0x41), Some("a"));
        // A longer text is the first code's alone.
        assert_eq!(text(0x42), Some("blog"));
        // One unit counts up over the range.
        assert_eq!(text(0x61), Some("A"));
        assert_eq!(text(0x62), Some("B"));
        assert_eq!(text(0x63), Some("C"));
        // An array gives each code its own.
        assert_eq!(text(0x100), Some("a"));
        assert_eq!(text(0x101), Some("bc"));
        assert_eq!(text(0x102), Some("d"));
        assert_eq!(text(0x103), None);
    }

    #[test]
    fn test_to_unicode_stops_growing_at_its_cap() {
        // Each range fills 65,536 four-byte codes no other range touches.
        let program = b"4 beginbfrange <00000000> <0000FFFF> <0000> <00010000> <0001FFFF> <0000> \
            <00020000> <0002FFFF> <0000> <00030000> <0003FFFF> <0000> endbfrange";
        let map = ToUnicode::parse(program, &Limits::default());
        assert_eq!(map.texts.len(), MAX_TO_UNICODE_CODES);
    }

    proptest! {
        #[test]
        fn test_cid_spans_agree_with_the_last_mapping_of_each_code(
            ranges in prop::collection::vec((1_u8..=2, 0_u32..64, 0_u32..16, 0_u32..1000), 0..24),
            codes in prop::collection::vec((1_u8..=2, 0_u32..96), 1..32),
        ) {
            let ranges: Vec<CidRange> = ranges
                .into_iter()
                .map(|(len, low, width, first_cid)| CidRange { first_cid, high: low + width, len, low })
                .collect();
            let mut spans = CidSpans::default();
            for &range in &ranges {
                spans.insert(range);
            }
            for (len, value) in codes {
                // What reading the ranges in order says: the last that covers the code.
                let expected = ranges
                    .iter()
                    .rev()
                    .find(|range| range.len == len && range.low <= value && value <= range.high)
                    .map_or(0, |range| range.first_cid + (value - range.low));
                prop_assert_eq!(spans.cid(Code { len, value }), expected);
            }
        }

        #[test]
        fn test_code_space_holds_exactly_the_codes_of_its_ranges(
            ranges in prop::collection::vec((1_u8..=2, 0_u32..64, 0_u32..16), 0..24),
            codes in prop::collection::vec((1_u8..=2, 0_u32..96), 1..32),
        ) {
            let mut space = CodeSpace::default();
            for &(len, low, width) in &ranges {
                space.insert(CodeRange { high: low + width, len, low });
            }
            for (len, value) in codes {
                let expected = ranges.iter().any(|&(range_len, low, width)| range_len == len && low <= value && value <= low + width);
                prop_assert_eq!(space.contains(Code { len, value }), expected);
            }
        }
    }

    #[test]
    fn test_cid_range_at_the_top_of_u32_does_not_overflow() {
        let program = b"1 begincodespacerange <0000> <FFFF> endcodespacerange \
            1 begincidrange <0000> <FFFF> 4294967295 endcidrange";
        let mut cmap = CMap::default();
        cmap.parse(program, &Limits::default());
        assert_eq!(cmap.cid(Code { len: 2, value: 1 }), u32::MAX);
    }

    #[test]
    fn test_reversed_range_is_ignored() {
        let program = b"1 begincodespacerange <00> <FF> endcodespacerange \
            1 begincidrange <30> <20> 5 endcidrange 1 beginbfrange <40> <3F> <0041> endbfrange";
        let mut cmap = CMap::default();
        cmap.parse(program, &Limits::default());
        assert_eq!(cmap.cid(Code { len: 1, value: 0x25 }), 0);
    }

    #[cfg(not(feature = "cjk-cmaps"))]
    #[test]
    fn test_unicode_cmap_maps_ascii_to_the_collection_latin_cids() {
        let cmap = CMap::predefined(b"UniCNS-UCS2-H");
        let cid = |value| cmap.cid(Code { len: 2, value });
        assert_eq!([cid(0x20), cid(0x41), cid(0x7E)], [1, 34, 95]);
        assert_eq!(cid(0x4E00), 0);
        // The half-width CMap maps ASCII elsewhere: it stays Identity.
        assert_eq!(CMap::predefined(b"UniJIS-UCS2-HW-H").cid(Code { len: 2, value: 0x41 }), 0x41);
    }

    #[cfg(feature = "cjk-cmaps")]
    #[test]
    fn test_bundled_cmaps_map_codes_as_adobe_writes_them() {
        let unicode = CMap::predefined(b"UniCNS-UCS2-H");
        let cid = |value| unicode.cid(Code { len: 2, value });
        assert_eq!([cid(0x20), cid(0x41), cid(0x7E), cid(0x4E00)], [1, 34, 95, 595]);
        assert_eq!(CMap::predefined(b"UniJIS-UCS2-HW-H").cid(Code { len: 2, value: 0x41 }), 264);
        // Shift-JIS: one byte for ASCII, two for kanji; the vertical CMap
        // replaces a few of the horizontal one's mappings and keeps the rest.
        let horizontal = CMap::predefined(b"90ms-RKSJ-H");
        let codes = |cmap: &CMap| {
            let (mut bytes, mut codes): (&[u8], Vec<Code>) = (&[0x41, 0x88, 0x9F, 0x81, 0x41], Vec::new());
            while !bytes.is_empty() {
                let code = cmap.next_code(bytes);
                bytes = &bytes[usize::from(code.len)..];
                codes.push(code);
            }
            codes.iter().map(|&code| cmap.cid(code)).collect::<Vec<_>>()
        };
        assert_eq!(codes(&horizontal), [264, 1125, 634]);
        let vertical = CMap::predefined(b"90ms-RKSJ-V");
        assert!(vertical.vertical && !horizontal.vertical);
        assert_eq!(codes(&vertical), [264, 1125, 7887]);
    }

    #[test]
    fn test_mixed_length_code_space_splits_codes() {
        // Shift-JIS style: one byte for 00..80, two bytes from 81 40.
        let program = b"2 begincodespacerange <00> <80> <8140> <9FFC> endcodespacerange \
            1 begincidrange <20> <7E> 1 endcidrange 1 begincidchar <8140> 633 endcidchar";
        let mut cmap = CMap::default();
        cmap.parse(program, &Limits::default());
        let mut rest = &b"A\x81\x40B"[..];
        let mut codes = Vec::new();
        while !rest.is_empty() {
            let code = cmap.next_code(rest);
            rest = &rest[usize::from(code.len)..];
            codes.push(code);
        }
        assert_eq!(codes, [Code { len: 1, value: 0x41 }, Code { len: 2, value: 0x8140 }, Code { len: 1, value: 0x42 }]);
        let cids: Vec<u32> = codes.iter().map(|&code| cmap.cid(code)).collect();
        assert_eq!(cids, [34, 633, 35]);
    }

    #[test]
    fn test_bf_sections_in_an_encoding_map_codes_to_cids() {
        let program = b"1 begincodespacerange <0000> <FFFF> endcodespacerange \
            1 beginbfchar <0041> <0024> endbfchar \
            2 beginbfrange <0050> <0051> <0030> <0060> <0061> [<0040> <00410042>] endbfrange";
        let mut cmap = CMap::default();
        cmap.parse(program, &Limits::default());
        let cid = |value: u32| cmap.cid(Code { len: 2, value });
        assert_eq!([cid(0x41), cid(0x50), cid(0x51), cid(0x60)], [0x24, 0x30, 0x31, 0x40]);
        // A destination of more than one value names no CID.
        assert_eq!(cid(0x61), 0);
    }
}
