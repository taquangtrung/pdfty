//! Typed dictionaries: each entry read as the type its place needs, and a
//! value of another type read as absent, as viewers ignore it.
//!
//! [`typed_dictionary!`] declares a struct of optional fields, each tied
//! to a key, and the `read` that fills it from a dictionary.

use crate::internal::core::error::Result;
use crate::internal::core::model::Rect;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString};

// ========================================================================
// Constants
// ========================================================================

/// Starts a text string in UTF-16BE.
const UTF16_BOM: &[u8] = &[0xFE, 0xFF];
/// Starts a text string in UTF-8 (PDF 2.0).
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
/// The first PDFDocEncoding code of the accents that replace control codes.
const FIRST_ACCENT: u8 = 0x18;
/// The first PDFDocEncoding code of the punctuation and letters that
/// replace the C1 controls, up to the euro sign.
const FIRST_HIGH: u8 = 0x80;
/// PDFDocEncoding from 0x18 to 0x1F, where Latin-1 has control codes.
const ACCENTS: [char; 8] =
    ['\u{02D8}', '\u{02C7}', '\u{02C6}', '\u{02D9}', '\u{02DD}', '\u{02DB}', '\u{02DA}', '\u{02DC}'];
/// PDFDocEncoding from 0x80 to 0xA0; 0x9F is undefined.
const HIGH: [char; 33] = [
    '\u{2022}',
    '\u{2020}',
    '\u{2021}',
    '\u{2026}',
    '\u{2014}',
    '\u{2013}',
    '\u{0192}',
    '\u{2044}',
    '\u{2039}',
    '\u{203A}',
    '\u{2212}',
    '\u{2030}',
    '\u{201E}',
    '\u{201C}',
    '\u{201D}',
    '\u{2018}',
    '\u{2019}',
    '\u{201A}',
    '\u{2122}',
    '\u{FB01}',
    '\u{FB02}',
    '\u{0141}',
    '\u{0152}',
    '\u{0160}',
    '\u{0178}',
    '\u{017D}',
    '\u{0131}',
    '\u{0142}',
    '\u{0153}',
    '\u{0161}',
    '\u{017E}',
    char::REPLACEMENT_CHARACTER,
    '\u{20AC}',
];
/// PDFDocEncoding codes with no character.
const UNDEFINED: [u8; 2] = [0x7F, 0xAD];

// ========================================================================
// Macros
// ========================================================================

/// Declares a struct of `Option` fields, each read from the entry `key`,
/// and a `read` that fills it from a dictionary through [`FromObject`].
macro_rules! typed_dictionary {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $( $(#[$field_meta:meta])* $field:ident: Option<$ty:ty> = $key:literal, )*
        }
    ) => {
        $(#[$meta])*
        $vis struct $name {
            $( $(#[$field_meta])* $field: Option<$ty>, )*
        }

        impl $name {
            /// Reads the entries of `dict`; one of the wrong type is absent.
            fn read(store: &$crate::internal::core::store::Store, dict: &$crate::internal::core::syntax::Dictionary) -> $crate::internal::core::error::Result<Self> {
                Ok(Self { $( $field: $crate::internal::core::model::typed::read_entry(store, dict, $key)?, )* })
            }
        }
    };
}

// ========================================================================
// Traits
// ========================================================================

/// A value read from an object of the file, references resolved.
pub(crate) trait FromObject: Sized {
    /// The value `object` holds, or `None` when it holds another type.
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>>;
}

// ========================================================================
// FromObject
// ========================================================================

impl FromObject for bool {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        Ok(match &*store.resolve(object)? {
            Object::Boolean(value) => Some(*value),
            _ => None,
        })
    }
}

impl FromObject for Dictionary {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        Ok(store.resolve(object)?.as_dict().ok().cloned())
    }
}

impl FromObject for f64 {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        Ok(store.resolve(object)?.as_number().ok())
    }
}

impl FromObject for i64 {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        Ok(store.resolve(object)?.as_integer().ok())
    }
}

impl FromObject for Name {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        Ok(store.resolve(object)?.as_name().ok().map(Name::from))
    }
}

/// Any value but null, resolved.
impl FromObject for Object {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        let resolved = store.resolve(object)?;
        Ok((*resolved != Object::Null).then(|| Object::clone(&resolved)))
    }
}

/// The reference itself, not what it points to.
impl FromObject for ObjectId {
    fn from_object(_store: &Store, object: &Object) -> Result<Option<Self>> {
        Ok(object.as_reference())
    }
}

/// A byte string, as written.
impl FromObject for PdfString {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        Ok(match &*store.resolve(object)? {
            Object::String(string) => Some(string.clone()),
            _ => None,
        })
    }
}

/// Four numbers, as corners in either order.
impl FromObject for Rect {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        let Some(numbers) = Vec::<f64>::from_object(store, object)? else { return Ok(None) };
        let [a, b, c, d] = numbers[..] else { return Ok(None) };
        Ok(Some(Rect { x0: a.min(c), x1: a.max(c), y0: b.min(d), y1: b.max(d) }))
    }
}

/// A text string, decoded.
impl FromObject for String {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        Ok(PdfString::from_object(store, object)?.map(|string| decode_text(&string.bytes)))
    }
}

/// An array whose every item is a `T`.
impl<T: FromObject> FromObject for Vec<T> {
    fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        let resolved = store.resolve(object)?;
        let Ok(items) = resolved.as_array() else { return Ok(None) };
        let mut values = Vec::with_capacity(items.len());
        for item in items {
            let Some(value) = T::from_object(store, item)? else { return Ok(None) };
            values.push(value);
        }
        Ok(Some(values))
    }
}

// ========================================================================
// Reading
// ========================================================================

/// The entry `key` of `dict` as a `T`, or `None` if absent or another type.
pub(crate) fn read_entry<T: FromObject>(store: &Store, dict: &Dictionary, key: &[u8]) -> Result<Option<T>> {
    match dict.get(key) {
        Some(value) => T::from_object(store, value),
        None => Ok(None),
    }
}

/// The text of a text string: UTF-16BE or UTF-8 after a byte order mark,
/// else PDFDocEncoding. A code with no character reads as U+FFFD.
#[must_use]
pub fn decode_text(bytes: &[u8]) -> String {
    if let Some(units) = bytes.strip_prefix(UTF16_BOM) {
        let units = units.as_chunks::<2>().0.iter().map(|pair| u16::from_be_bytes(*pair));
        return char::decode_utf16(units).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)).collect();
    }
    if let Some(text) = bytes.strip_prefix(UTF8_BOM) {
        return String::from_utf8_lossy(text).into_owned();
    }
    bytes.iter().map(|&byte| pdf_doc_char(byte)).collect()
}

/// Encodes `text` in PDFDocEncoding, returning `None` if any character has
/// no code in that encoding.
pub(crate) fn encode_pdf_doc(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let byte = if let Some(index) = ACCENTS.iter().position(|&accent| accent == ch) {
            FIRST_ACCENT + u8::try_from(index).ok()?
        } else if ch != char::REPLACEMENT_CHARACTER
            && let Some(index) = HIGH.iter().position(|&high| high == ch)
        {
            FIRST_HIGH + u8::try_from(index).ok()?
        } else {
            let byte = u8::try_from(u32::from(ch)).ok()?;
            if pdf_doc_char(byte) != ch {
                return None;
            }
            byte
        };
        out.push(byte);
    }
    Some(out)
}

/// `text` as a text string: PDFDocEncoding where every character has a
/// code there, else UTF-16BE after its byte order mark.
pub(crate) fn encode_text(text: &str) -> PdfString {
    let bytes = encode_pdf_doc(text)
        .unwrap_or_else(|| UTF16_BOM.iter().copied().chain(text.encode_utf16().flat_map(u16::to_be_bytes)).collect());
    PdfString::literal(bytes)
}

/// The character of one PDFDocEncoding code.
fn pdf_doc_char(byte: u8) -> char {
    if UNDEFINED.contains(&byte) {
        return char::REPLACEMENT_CHARACTER;
    }
    let accent = byte.checked_sub(FIRST_ACCENT).and_then(|index| ACCENTS.get(usize::from(index)));
    let high = byte.checked_sub(FIRST_HIGH).and_then(|index| HIGH.get(usize::from(index)));
    accent.or(high).copied().unwrap_or(char::from(byte))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_text_string_reads_each_encoding() {
        assert_eq!(decode_text(b"\xFE\xFF\x00A\xD8\x3D\xDE\x00"), "A\u{1F600}");
        assert_eq!(decode_text(b"\xEF\xBB\xBFcaf\xC3\xA9"), "caf\u{E9}");
        // PDFDocEncoding differs from Latin-1 at the accents and at 0x80
        // to 0xA0, and leaves 0x9F and 0xAD undefined.
        assert_eq!(decode_text(b"\x18\x80\x9F\xA0\xAD\xE9"), "\u{02D8}\u{2022}\u{FFFD}\u{20AC}\u{FFFD}\u{E9}");
        assert_eq!(encode_pdf_doc("été€"), Some(vec![0xE9, b't', 0xE9, 0xA0]));
        assert_eq!(encode_pdf_doc("\u{FFFD}"), None);
        assert_eq!(encode_pdf_doc("\u{1F600}"), None);
        // Text outside PDFDocEncoding goes to UTF-16BE, and reads back.
        for text in ["plain", "été", "日本\u{1F600}"] {
            assert_eq!(decode_text(&encode_text(text).bytes), text);
        }
        assert_eq!(encode_text("été").bytes.as_ref(), [0xE9, b't', 0xE9]);
    }

    #[test]
    fn test_entry_of_the_wrong_type_reads_as_absent() {
        let store = Store::new(crate::internal::core::limits::Limits::default());
        let dict = Dictionary::from_iter([
            (Name::from(b"Box"), Object::Array(vec![Object::Integer(1), Object::Name(Name::from(b"x"))])),
            (Name::from(b"Count"), Object::Real(2.5)),
            (Name::from(b"Corners"), Object::Array([4, 3, 2, 1].map(Object::Integer).to_vec())),
        ]);
        assert_eq!(read_entry::<Rect>(&store, &dict, b"Box").unwrap(), None);
        assert_eq!(read_entry::<i64>(&store, &dict, b"Count").unwrap(), None);
        let corners = read_entry::<Rect>(&store, &dict, b"Corners").unwrap();
        assert_eq!(corners, Some(Rect { x0: 2.0, x1: 4.0, y0: 1.0, y1: 3.0 }));
    }
}
