//! Simple font encodings: from a character code to a glyph name, and from a
//! glyph name to Unicode.

use std::borrow::Cow;

use crate::internal::core::error::Result;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object};

use crate::internal::content::font::data::{
    DINGBAT_LIST, GLYPH_LIST, MAC_ROMAN, STANDARD, SYMBOL, WIN_ANSI, ZAPF_DINGBATS,
};
use crate::internal::content::font::tex_names::TEX_GLYPHS;

// ========================================================================
// Constants
// ========================================================================

/// The number of codes a simple font has.
pub(crate) const CODE_COUNT: usize = 256;

/// `uniXXXX` names one code point in four hexadecimal digits.
const UNI_PREFIX: &str = "uni";
const UNI_DIGITS: usize = 4;

/// `uXXXX` to `uXXXXXX` names one code point in four to six digits.
const U_PREFIX: &str = "u";
const U_DIGITS: std::ops::RangeInclusive<usize> = 4..=6;

const HEX_RADIX: u32 = 16;

// ========================================================================
// Data Structures
// ========================================================================

/// The glyph name of each code, or `None` where the encoding has none.
pub(crate) type GlyphNames = Vec<Option<Cow<'static, str>>>;

/// An encoding PDF predefines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BaseEncoding {
    MacRoman,
    Standard,
    /// The built-in encoding of Symbol, which no file can name.
    Symbol,
    WinAnsi,
    /// The built-in encoding of ZapfDingbats, which no file can name.
    ZapfDingbats,
}

/// What a font's `/Encoding` says.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FontEncoding {
    /// The predefined encoding it starts from; `None` means the font
    /// program's own.
    pub(crate) base: Option<BaseEncoding>,
    /// The codes `/Differences` renames, in order.
    pub(crate) differences: Vec<Difference>,
}

/// One code that `/Differences` gives a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Difference {
    pub(crate) code: u8,
    pub(crate) name: String,
}

// ========================================================================
// BaseEncoding
// ========================================================================

impl BaseEncoding {
    /// The encoding for a name in `/Encoding` or `/BaseEncoding`.
    /// `MacExpertEncoding` is read as the font's own, as other readers do.
    fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"MacRomanEncoding" => Some(Self::MacRoman),
            b"StandardEncoding" => Some(Self::Standard),
            b"WinAnsiEncoding" => Some(Self::WinAnsi),
            _ => None,
        }
    }

    pub(crate) fn names(self) -> GlyphNames {
        let table = match self {
            Self::MacRoman => &MAC_ROMAN,
            Self::Standard => &STANDARD,
            Self::Symbol => &SYMBOL,
            Self::WinAnsi => &WIN_ANSI,
            Self::ZapfDingbats => &ZAPF_DINGBATS,
        };
        table.iter().map(|name| name.map(Cow::Borrowed)).collect()
    }

    /// What a glyph name says in a font of this encoding: ZapfDingbats has
    /// names of its own.
    pub(crate) fn text_for_name(self, name: &str) -> Option<String> {
        let known = DINGBAT_LIST.binary_search_by(|(entry, _)| (*entry).cmp(name)).ok();
        match known.filter(|_| self == Self::ZapfDingbats) {
            Some(index) => char::from_u32(DINGBAT_LIST[index].1).map(String::from),
            None => text_for_name(name),
        }
    }
}

// ========================================================================
// FontEncoding
// ========================================================================

impl FontEncoding {
    /// Reads `/Encoding` from a simple font's dictionary.
    pub(crate) fn read(store: &Store, font: &Dictionary) -> Result<Self> {
        let Some(encoding) = store.get_key(font, b"Encoding")? else { return Ok(Self::default()) };
        match &*encoding {
            Object::Name(name) => Ok(Self { base: BaseEncoding::from_name(name.as_bytes()), differences: Vec::new() }),
            Object::Dictionary(dict) => {
                let base = store.get_key(dict, b"BaseEncoding")?;
                let base = base.as_deref().and_then(|base| base.as_name().ok()).and_then(BaseEncoding::from_name);
                let differences = match store.get_key(dict, b"Differences")? {
                    Some(differences) => read_differences(store, differences.as_array().unwrap_or_default())?,
                    None => Vec::new(),
                };
                Ok(Self { base, differences })
            }
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Integer(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::Stream(_)
            | Object::String(_) => Ok(Self::default()),
        }
    }

    /// The name of every code: the base encoding's, or `fallback` where the
    /// font program's own encoding applies, with the differences over it.
    pub(crate) fn names(&self, fallback: Option<BaseEncoding>) -> Option<GlyphNames> {
        let base = self.base.or(fallback);
        if base.is_none() && self.differences.is_empty() {
            return None;
        }
        Some(self.renamed(base.map_or_else(|| vec![None; CODE_COUNT], BaseEncoding::names)))
    }

    /// `names`, one for each code, with those `/Differences` gives in place
    /// of its codes' own.
    pub(crate) fn renamed(&self, mut names: GlyphNames) -> GlyphNames {
        for difference in &self.differences {
            names[usize::from(difference.code)] = Some(Cow::Owned(difference.name.clone()));
        }
        names
    }
}

/// `[code /name /name code /name ...]`: each name takes the next code.
fn read_differences(store: &Store, items: &[Object]) -> Result<Vec<Difference>> {
    let mut differences = Vec::new();
    let mut code: Option<u8> = None;
    for item in items {
        match &*store.resolve(item)? {
            Object::Integer(value) => code = u8::try_from(*value).ok(),
            Object::Name(name) => {
                if let Some(at) = code {
                    differences
                        .push(Difference { code: at, name: String::from_utf8_lossy(name.as_bytes()).into_owned() });
                    code = at.checked_add(1);
                }
            }
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Dictionary(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::Stream(_)
            | Object::String(_) => {}
        }
    }
    Ok(differences)
}

// ========================================================================
// Glyph names
// ========================================================================

/// What a glyph name says, by the Adobe Glyph List's rules: the
/// characters of each part of a ligature's name, as in `f_i`, or of a
/// `uni` name of several. TeX's names are read too.
pub(crate) fn text_for_name(name: &str) -> Option<String> {
    let base = name.split('.').next().unwrap_or(name);
    let mut text = String::new();
    for part in base.split('_') {
        // First, as `unionsqtext` would else be a broken `uni` name.
        if let Some(symbol) = tex_text(part) {
            text.push_str(symbol);
            continue;
        }
        match part.strip_prefix(UNI_PREFIX).filter(|digits| digits.len() > UNI_DIGITS) {
            Some(digits) if digits.len().is_multiple_of(UNI_DIGITS) && digits.is_ascii() => {
                for start in (0..digits.len()).step_by(UNI_DIGITS) {
                    let unit = u32::from_str_radix(&digits[start..start + UNI_DIGITS], HEX_RADIX).ok()?;
                    text.push(char::from_u32(unit)?);
                }
            }
            Some(_) | None => text.push(unicode_for_name(part).and_then(char::from_u32)?),
        }
    }
    Some(text)
}

/// What a name of TeX's math fonts says.
fn tex_text(name: &str) -> Option<&'static str> {
    TEX_GLYPHS.binary_search_by(|(entry, _)| (*entry).cmp(name)).ok().map(|index| TEX_GLYPHS[index].1)
}

/// The Unicode code point a glyph name stands for: from the Adobe Glyph
/// List, or from a `uniXXXX` or `uXXXX` name. A suffix such as `.sc` is
/// ignored.
pub(crate) fn unicode_for_name(name: &str) -> Option<u32> {
    let base = name.split('.').next().unwrap_or(name);
    if let Ok(index) = GLYPH_LIST.binary_search_by(|(entry, _)| entry.as_bytes().cmp(base.as_bytes())) {
        return Some(GLYPH_LIST[index].1);
    }
    let hex = |digits: &str| u32::from_str_radix(digits, HEX_RADIX).ok().filter(|_| digits.is_ascii());
    if let Some(digits) = base.strip_prefix(UNI_PREFIX)
        && digits.len() >= UNI_DIGITS
    {
        return hex(&digits[..UNI_DIGITS]);
    }
    if let Some(digits) = base.strip_prefix(U_PREFIX)
        && U_DIGITS.contains(&digits.len())
    {
        return hex(digits);
    }
    None
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ligature_names_say_every_part() {
        assert_eq!(text_for_name("f_f_i.liga").as_deref(), Some("ffi"));
        assert_eq!(text_for_name("uni00410042").as_deref(), Some("AB"));
        assert_eq!(text_for_name("fi").as_deref(), Some("\u{FB01}"));
        assert_eq!(text_for_name("f_nosuch"), None);
    }

    #[test]
    fn test_every_tex_name_says_its_symbol() {
        // One out of order would not be found, and one the Adobe Glyph
        // List has too would say what that says.
        for (name, text) in TEX_GLYPHS {
            assert_eq!(text_for_name(name).as_deref(), Some(*text), "{name}");
        }
        assert_eq!(text_for_name("logicalandtext").as_deref(), Some("\u{22C0}"));
        assert_eq!(text_for_name("notlessdblequal").as_deref(), Some("\u{2266}\u{338}"));
    }

    #[test]
    fn test_unicode_for_names() {
        assert_eq!(unicode_for_name("A"), Some(0x41));
        assert_eq!(unicode_for_name("quoteright"), Some(0x2019));
        assert_eq!(unicode_for_name("a.sc"), Some(0x61));
        assert_eq!(unicode_for_name("uni20AC"), Some(0x20AC));
        assert_eq!(unicode_for_name("uni20ACFFFF"), Some(0x20AC));
        assert_eq!(unicode_for_name("u1F600"), Some(0x1F600));
        assert_eq!(unicode_for_name("g123"), None);
    }

    #[test]
    fn test_differences_override_the_base() {
        let encoding = FontEncoding {
            base: Some(BaseEncoding::WinAnsi),
            differences: vec![Difference { code: 0x41, name: "Alpha".to_owned() }],
        };
        let names = encoding.names(None).unwrap();
        assert_eq!(names[0x41].as_deref(), Some("Alpha"));
        assert_eq!(names[0x80].as_deref(), Some("Euro"));
    }

    #[test]
    fn test_differences_take_consecutive_codes() {
        let store = Store::new(crate::internal::core::limits::Limits::default());
        let items = [
            Object::Integer(254),
            Object::Name(b"a".into()),
            Object::Name(b"b".into()),
            Object::Name(b"c".into()),
            Object::Integer(7),
            Object::Name(b"d".into()),
        ];
        let differences = read_differences(&store, &items).unwrap();
        let codes: Vec<(u8, &str)> = differences.iter().map(|d| (d.code, d.name.as_str())).collect();
        // The name after code 255 has no code and is dropped.
        assert_eq!(codes, [(254, "a"), (255, "b"), (7, "d")]);
    }
}
