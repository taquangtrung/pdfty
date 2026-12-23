//! Writes objects as PDF syntax.

use std::io::{self, Write};

use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString, Stream, StringFormat};

// ========================================================================
// Constants
// ========================================================================

/// Digits kept after the point when writing a real.
const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
const DECIMAL_BASE: u64 = 10;
/// Enough for any `i64` and for the ten-digit offsets of an xref table.
const MAX_INTEGER_DIGITS: usize = 20;

// ========================================================================
// Serializing
// ========================================================================

/// Writes `n g obj`, the object, and `endobj`.
pub(crate) fn write_indirect(out: &mut impl Write, id: ObjectId, object: &Object) -> io::Result<()> {
    write_indirect_renumbered(out, id, object, &Some)
}

/// Writes `n g obj`, the object with each reference replaced through
/// `renumber` (null where it gives `None`), and `endobj`.
pub(crate) fn write_indirect_renumbered(
    out: &mut impl Write,
    id: ObjectId,
    object: &Object,
    renumber: &impl Fn(ObjectId) -> Option<ObjectId>,
) -> io::Result<()> {
    write_integer(out, i64::from(id.number), 0)?;
    out.write_all(b" ")?;
    write_integer(out, i64::from(id.generation), 0)?;
    out.write_all(b" obj\n")?;
    write_renumbered(out, object, renumber)?;
    out.write_all(b"\nendobj\n")
}

/// Writes one object in PDF syntax, as a save writes it.
pub fn write_object(out: &mut impl Write, object: &Object) -> io::Result<()> {
    write_renumbered(out, object, &Some)
}

fn write_renumbered(
    out: &mut impl Write,
    object: &Object,
    renumber: &impl Fn(ObjectId) -> Option<ObjectId>,
) -> io::Result<()> {
    match object {
        Object::Array(items) => {
            out.write_all(b"[")?;
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.write_all(b" ")?;
                }
                write_renumbered(out, item, renumber)?;
            }
            out.write_all(b"]")
        }
        Object::Boolean(value) => out.write_all(if *value { b"true" } else { b"false" }),
        Object::Dictionary(dict) => write_dict(out, dict, None, renumber),
        Object::Integer(value) => write_integer(out, *value, 0),
        Object::Name(name) => write_name(out, name),
        Object::Null => out.write_all(b"null"),
        Object::Real(value) => write_real(out, *value),
        Object::Reference(id) => match renumber(*id) {
            Some(id) => {
                write_integer(out, i64::from(id.number), 0)?;
                out.write_all(b" ")?;
                write_integer(out, i64::from(id.generation), 0)?;
                out.write_all(b" R")
            }
            None => out.write_all(b"null"),
        },
        Object::Stream(stream) => write_stream(out, stream, renumber),
        Object::String(string) => write_string(out, string),
    }
}

/// Writes a dictionary; `length`, if given, replaces its `/Length`.
fn write_dict(
    out: &mut impl Write,
    dict: &Dictionary,
    length: Option<usize>,
    renumber: &impl Fn(ObjectId) -> Option<ObjectId>,
) -> io::Result<()> {
    out.write_all(b"<<")?;
    for (key, value) in dict.iter() {
        if length.is_some() && key.as_bytes() == b"Length" {
            continue;
        }
        write_name(out, key)?;
        out.write_all(b" ")?;
        write_renumbered(out, value, renumber)?;
    }
    if let Some(length) = length {
        out.write_all(b"/Length ")?;
        write_integer(out, i64::try_from(length).unwrap_or(i64::MAX), 0)?;
    }
    out.write_all(b">>")
}

fn write_stream(
    out: &mut impl Write,
    stream: &Stream,
    renumber: &impl Fn(ObjectId) -> Option<ObjectId>,
) -> io::Result<()> {
    write_dict(out, &stream.dict, Some(stream.data.len()), renumber)?;
    out.write_all(b"\nstream\n")?;
    out.write_all(&stream.data)?;
    out.write_all(b"\nendstream")
}

/// Writes `value` in decimal, padded with zeros to at least `width` digits,
/// without the formatting machinery, which dominates writing many small
/// objects.
pub(crate) fn write_integer(out: &mut impl Write, value: i64, width: usize) -> io::Result<()> {
    let mut digits = [b'0'; MAX_INTEGER_DIGITS];
    let mut at = digits.len();
    let mut rest = value.unsigned_abs();
    loop {
        at -= 1;
        digits[at] = b'0' + u8::try_from(rest % DECIMAL_BASE).unwrap_or(0);
        rest /= DECIMAL_BASE;
        if rest == 0 {
            break;
        }
    }
    at = at.min(digits.len().saturating_sub(width));
    if value < 0 {
        out.write_all(b"-")?;
    }
    out.write_all(&digits[at..])
}

/// Writes a name, escaping as `#xx` every byte that is not a regular
/// printable character.
fn write_name(out: &mut impl Write, name: &Name) -> io::Result<()> {
    out.write_all(b"/")?;
    for &byte in name.as_bytes() {
        let plain = (b'!'..=b'~').contains(&byte) && !b"()<>[]{}/%#".contains(&byte);
        if plain {
            out.write_all(&[byte])?;
        } else {
            out.write_all(&[b'#', HEX_DIGITS[usize::from(byte >> 4)], HEX_DIGITS[usize::from(byte & 0x0F)]])?;
        }
    }
    Ok(())
}

/// Writes a real so that it reads back as the same number, in the shortest
/// such text and without an exponent, which PDF has none of. A value that
/// is not finite, and a negative zero, are written as 0.0, the only safe
/// choices.
fn write_real(out: &mut impl Write, value: f64) -> io::Result<()> {
    let text = if value.is_finite() { plain_decimal(value) } else { "0.0".to_owned() };
    out.write_all(if text == "-0.0" { b"0.0" } else { text.as_bytes() })
}

/// The shortest decimal without an exponent that reads back as `value`:
/// the digits Rust prints for it, with the point moved where its
/// exponent puts it. Fewer digits would read back as another number, as
/// six places turned 10666.666666666333 into 10666.666667.
fn plain_decimal(value: f64) -> String {
    let text = format!("{value:e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent = exponent.parse::<i32>().unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    // The point stands after the first digit; the exponent moves it.
    let point = 1 + exponent;
    let sign = if negative { "-" } else { "" };
    if point <= 0 {
        let zeros = usize::try_from(-point).unwrap_or(0);
        format!("{sign}0.{}{digits}", "0".repeat(zeros))
    } else {
        let point = usize::try_from(point).unwrap_or(usize::MAX);
        if point >= digits.len() {
            format!("{sign}{digits}{}.0", "0".repeat(point - digits.len()))
        } else {
            format!("{sign}{}.{}", &digits[..point], &digits[point..])
        }
    }
}

fn write_string(out: &mut impl Write, string: &PdfString) -> io::Result<()> {
    match string.format {
        StringFormat::Hexadecimal => {
            out.write_all(b"<")?;
            for &byte in &string.bytes {
                out.write_all(&[HEX_DIGITS[usize::from(byte >> 4)], HEX_DIGITS[usize::from(byte & 0x0F)]])?;
            }
            out.write_all(b">")
        }
        StringFormat::Literal => {
            out.write_all(b"(")?;
            for &byte in &string.bytes {
                match byte {
                    b'(' | b')' | b'\\' => out.write_all(&[b'\\', byte])?,
                    // A raw CR would be read back as LF.
                    b'\r' => out.write_all(b"\\r")?,
                    _ => out.write_all(&[byte])?,
                }
            }
            out.write_all(b")")
        }
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn test_write_integer_pads_and_signs() {
        let mut out = Vec::new();
        write_integer(&mut out, 42, 5).unwrap();
        out.push(b' ');
        write_integer(&mut out, -7, 0).unwrap();
        out.push(b' ');
        write_integer(&mut out, i64::MIN, 0).unwrap();
        out.push(b' ');
        write_integer(&mut out, 1_234_567, 3).unwrap();
        assert_eq!(out, b"00042 -7 -9223372036854775808 1234567");
    }
    use crate::internal::core::limits::Limits;
    use crate::internal::core::syntax::parser::Parser;

    fn written(object: &Object) -> Vec<u8> {
        let mut out = Vec::new();
        write_object(&mut out, object).unwrap();
        out
    }

    #[test]
    fn test_reals_have_no_exponent_or_trailing_zeros() {
        assert_eq!(written(&Object::Real(1e-7)), b"0.0000001");
        assert_eq!(written(&Object::Real(-2.5)), b"-2.5");
        assert_eq!(written(&Object::Real(1e20)), b"100000000000000000000.0");
        assert_eq!(written(&Object::Real(0.5)), b"0.5");
        assert_eq!(written(&Object::Real(f64::NAN)), b"0.0");
        assert_eq!(written(&Object::Real(-0.0)), b"0.0");
    }

    #[test]
    fn test_reals_keep_every_digit() {
        // Six places, as before, read back as 10666.666667.
        assert_eq!(written(&Object::Real(10_666.666_666_666_333)), b"10666.666666666333");
        for value in [f64::MAX, f64::MIN_POSITIVE, 1.0 / 3.0, 123_456.789_012_345_67] {
            let text = written(&Object::Real(value));
            let text = std::str::from_utf8(&text).unwrap();
            assert!(!text.contains(['e', 'E']), "{text}");
            assert_eq!(text.parse::<f64>().ok().map(f64::to_bits), Some(value.to_bits()), "{text}");
        }
    }

    #[test]
    fn test_name_escapes_delimiters_and_spaces() {
        assert_eq!(written(&Object::Name(Name::from(b"A B/(#)"))), b"/A#20B#2F#28#23#29");
    }

    fn arbitrary_object() -> impl Strategy<Value = Object> {
        let leaf = prop_oneof![
            any::<bool>().prop_map(Object::Boolean),
            (i64::MIN + 1..=i64::MAX).prop_map(Object::Integer),
            proptest::collection::vec(any::<u8>(), 0..8).prop_map(|bytes| Object::Name(Name::from(bytes))),
            Just(Object::Null),
            any::<f64>().prop_filter("finite", |value| value.is_finite()).prop_map(Object::Real),
            (any::<u32>(), any::<u16>())
                .prop_map(|(number, generation)| Object::Reference(ObjectId::new(number, generation))),
            (proptest::collection::vec(any::<u8>(), 0..16), any::<bool>()).prop_map(|(bytes, hex)| {
                Object::String(PdfString {
                    bytes: bytes.into(),
                    format: if hex { StringFormat::Hexadecimal } else { StringFormat::Literal },
                })
            }),
        ];
        leaf.prop_recursive(3, 24, 4, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..4).prop_map(Object::Array),
                proptest::collection::vec((proptest::collection::vec(any::<u8>(), 1..6), inner), 0..4).prop_map(
                    |entries| {
                        // Null values are dropped by the parser, as the spec says.
                        Object::Dictionary(
                            entries
                                .into_iter()
                                .filter(|(_, value)| *value != Object::Null)
                                .map(|(key, value)| (Name::from(key), value))
                                .collect(),
                        )
                    }
                ),
            ]
        })
    }

    proptest! {
        #[test]
        fn test_written_objects_parse_back_equal(object in arbitrary_object()) {
            let bytes = written(&object);
            prop_assert_eq!(Parser::new(&bytes, 0, true, &Limits::default()).parse_object().unwrap(), object);
        }
    }
}
