//! The page's font, its program and its CMaps taken from the input.

use bytes::Bytes;
use pdfty::{Dictionary, Name, Object, Store, Stream};

use super::page::{numbers, stream_of};
use super::parts::Parts;

// ========================================================================
// Functions
// ========================================================================

/// The font `choice` picks. A new kind takes one of the choices past the
/// first four, which otherwise repeat them, so that saved inputs keep
/// theirs.
pub(crate) fn font(store: &mut Store, parts: &Parts<'_>, choice: u8) -> Object {
    match choice % 8 {
        0 => simple(store, parts, b"Type1", b"FontFile3", Some(b"Type1C")),
        1 | 5 => simple(store, parts, b"TrueType", b"FontFile2", None),
        2 | 6 => type0(store, parts),
        4 => simple(store, parts, b"Type1", b"FontFile", None),
        _ => type3(store, parts),
    }
}

/// A simple font whose program is `parts.program`, under `key` in the
/// descriptor and labeled `program_subtype`.
fn simple(store: &mut Store, parts: &Parts<'_>, subtype: &[u8], key: &[u8], program_subtype: Option<&[u8]>) -> Object {
    let mut descriptor = Dictionary::from_iter([
        (Name::from(b"Flags"), Object::Integer(32)),
        (Name::from(b"FontBBox"), numbers(&[0.0, 0.0, 1000.0, 1000.0])),
        (Name::from(b"FontName"), Object::Name(Name::from(b"FuzzFont"))),
        (Name::from(b"Type"), Object::Name(Name::from(b"FontDescriptor"))),
    ]);
    if !parts.program.is_empty() {
        let mut dict = Dictionary::new();
        if let Some(program_subtype) = program_subtype {
            dict.insert(b"Subtype", Object::Name(Name::from(program_subtype)));
        }
        descriptor.insert(key, Object::Stream(Stream::new(dict, Bytes::copy_from_slice(parts.program))));
    }
    let widths: Vec<Object> = (0..=255).map(|code| Object::Integer(i64::from(code % 7) * 100 + 300)).collect();
    let to_unicode = stream_of(store, parts.to_unicode);
    let dict = Dictionary::from_iter([
        (Name::from(b"BaseFont"), Object::Name(Name::from(b"FuzzFont"))),
        (
            Name::from(b"Encoding"),
            Object::Dictionary(Dictionary::from_iter([(
                Name::from(b"Differences"),
                Object::Array(vec![
                    Object::Integer(97),
                    Object::Name(Name::from(b"a")),
                    Object::Name(Name::from(b"uni0062")),
                    Object::Integer(255),
                    Object::Name(Name::from(b"z")),
                ]),
            )])),
        ),
        (Name::from(b"FirstChar"), Object::Integer(0)),
        (Name::from(b"FontDescriptor"), Object::Dictionary(descriptor)),
        (Name::from(b"LastChar"), Object::Integer(255)),
        (Name::from(b"Subtype"), Object::Name(Name::from(subtype))),
        (Name::from(b"ToUnicode"), Object::Reference(to_unicode)),
        (Name::from(b"Type"), Object::Name(Name::from(b"Font"))),
        (Name::from(b"Widths"), Object::Array(widths)),
    ]);
    Object::Dictionary(dict)
}

/// A Type 0 font over a CIDFontType2 whose program is `parts.program`,
/// with `parts.encoding` as its CMap.
fn type0(store: &mut Store, parts: &Parts<'_>) -> Object {
    let program = stream_of(store, parts.program);
    let encoding = stream_of(store, parts.encoding);
    let to_unicode = stream_of(store, parts.to_unicode);
    let descendant = Dictionary::from_iter([
        (Name::from(b"BaseFont"), Object::Name(Name::from(b"FuzzFont"))),
        (
            Name::from(b"CIDSystemInfo"),
            Object::Dictionary(Dictionary::from_iter([
                (Name::from(b"Ordering"), Object::Name(Name::from(b"Identity"))),
                (Name::from(b"Registry"), Object::Name(Name::from(b"Adobe"))),
                (Name::from(b"Supplement"), Object::Integer(0)),
            ])),
        ),
        (Name::from(b"DW"), Object::Integer(500)),
        (
            Name::from(b"FontDescriptor"),
            Object::Dictionary(Dictionary::from_iter([
                (Name::from(b"Flags"), Object::Integer(4)),
                (Name::from(b"FontBBox"), numbers(&[0.0, 0.0, 1000.0, 1000.0])),
                (Name::from(b"FontFile2"), Object::Reference(program)),
                (Name::from(b"FontName"), Object::Name(Name::from(b"FuzzFont"))),
                (Name::from(b"Type"), Object::Name(Name::from(b"FontDescriptor"))),
            ])),
        ),
        (Name::from(b"Subtype"), Object::Name(Name::from(b"CIDFontType2"))),
        (Name::from(b"Type"), Object::Name(Name::from(b"Font"))),
    ]);
    Object::Dictionary(Dictionary::from_iter([
        (Name::from(b"BaseFont"), Object::Name(Name::from(b"FuzzFont"))),
        (Name::from(b"DescendantFonts"), Object::Array(vec![Object::Dictionary(descendant)])),
        (Name::from(b"Encoding"), Object::Reference(encoding)),
        (Name::from(b"Subtype"), Object::Name(Name::from(b"Type0"))),
        (Name::from(b"ToUnicode"), Object::Reference(to_unicode)),
        (Name::from(b"Type"), Object::Name(Name::from(b"Font"))),
    ]))
}

/// A Type 3 font whose one glyph's procedure is `parts.program`.
fn type3(store: &mut Store, parts: &Parts<'_>) -> Object {
    let procedure = stream_of(store, parts.program);
    Object::Dictionary(Dictionary::from_iter([
        (
            Name::from(b"CharProcs"),
            Object::Dictionary(Dictionary::from_iter([(Name::from(b"a"), Object::Reference(procedure))])),
        ),
        (
            Name::from(b"Encoding"),
            Object::Dictionary(Dictionary::from_iter([(
                Name::from(b"Differences"),
                Object::Array(vec![Object::Integer(97), Object::Name(Name::from(b"a"))]),
            )])),
        ),
        (Name::from(b"FirstChar"), Object::Integer(97)),
        (Name::from(b"FontBBox"), numbers(&[0.0, 0.0, 1.0, 1.0])),
        (Name::from(b"FontMatrix"), numbers(&[0.001, 0.0, 0.0, 0.001, 0.0, 0.0])),
        (Name::from(b"LastChar"), Object::Integer(97)),
        (Name::from(b"Subtype"), Object::Name(Name::from(b"Type3"))),
        (Name::from(b"Type"), Object::Name(Name::from(b"Font"))),
        (Name::from(b"Widths"), Object::Array(vec![Object::Integer(500)])),
    ]))
}
