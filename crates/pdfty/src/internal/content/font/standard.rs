//! Substitutes for fonts a file names without embedding.
//!
//! A font is matched to one of the standard 14 by its name and its
//! descriptor: `Arial,Bold` and `Helvetica-Bold` both draw with the bold
//! sans serif. The substitutes are the bundled standard 14 fonts, bare
//! CFF data embedded by the `standard-fonts` feature; without it no
//! substitute is found. Their widths are built in either way, so text
//! still advances as it would with the faces.

use crate::internal::core::model::StandardFont;

use crate::internal::content::font::encoding::{BaseEncoding, CODE_COUNT, GlyphNames};
use crate::internal::content::font::metrics::METRICS;

// ========================================================================
// Constants
// ========================================================================

/// `/Flags` bits from ISO 32000-2, Table 121.
const FLAG_FIXED_PITCH: i64 = 1;
const FLAG_SERIF: i64 = 1 << 1;
const FLAG_ITALIC: i64 = 1 << 6;
const FLAG_FORCE_BOLD: i64 = 1 << 18;

/// A `/FontWeight` at or above this is bold.
const BOLD_WEIGHT: f64 = 600.0;

/// A subset font's name starts with six capitals and a plus sign.
const SUBSET_TAG_LEN: usize = 7;

/// Words in a font name that mean a style.
const BOLD_WORDS: [&str; 5] = ["Bold", "Black", "Heavy", "Semibold", "Demi"];
const ITALIC_WORDS: [&str; 2] = ["Italic", "Oblique"];
const FIXED_WORDS: [&str; 3] = ["Courier", "Mono", "Consol"];
const SERIF_WORDS: [&str; 5] = ["Times", "Serif", "Roman", "Georgia", "Garamond"];

/// The standard 14 names and the aliases common viewers know them by: a
/// font named so is loaded as that font, never
/// stretched to the widths a file gives.
const STANDARD_NAMES: [&str; 60] = [
    "Courier",
    "CourierNew",
    "CourierNewPSMT",
    "Courier-Bold",
    "CourierNew,Bold",
    "Courier,Bold",
    "CourierNewPS-BoldMT",
    "CourierNew-Bold",
    "Courier-Oblique",
    "CourierNew,Italic",
    "Courier,Italic",
    "CourierNewPS-ItalicMT",
    "CourierNew-Italic",
    "Courier-BoldOblique",
    "CourierNew,BoldItalic",
    "Courier,BoldItalic",
    "CourierNewPS-BoldItalicMT",
    "CourierNew-BoldItalic",
    "Helvetica",
    "ArialMT",
    "Arial",
    "Helvetica-Bold",
    "Arial-BoldMT",
    "Arial,Bold",
    "Arial-Bold",
    "Helvetica,Bold",
    "Helvetica-Oblique",
    "Arial-ItalicMT",
    "Arial,Italic",
    "Arial-Italic",
    "Helvetica,Italic",
    "Helvetica-Italic",
    "Helvetica-BoldOblique",
    "Arial-BoldItalicMT",
    "Arial,BoldItalic",
    "Arial-BoldItalic",
    "Helvetica,BoldItalic",
    "Helvetica-BoldItalic",
    "Times-Roman",
    "TimesNewRomanPSMT",
    "TimesNewRoman",
    "TimesNewRomanPS",
    "Times-Bold",
    "TimesNewRomanPS-BoldMT",
    "TimesNewRoman,Bold",
    "TimesNewRomanPS-Bold",
    "TimesNewRoman-Bold",
    "Times-Italic",
    "TimesNewRomanPS-ItalicMT",
    "TimesNewRoman,Italic",
    "TimesNewRomanPS-Italic",
    "TimesNewRoman-Italic",
    "Times-BoldItalic",
    "TimesNewRomanPS-BoldItalicMT",
    "TimesNewRoman,BoldItalic",
    "TimesNewRomanPS-BoldItalic",
    "TimesNewRoman-BoldItalic",
    "Symbol",
    "SymbolMT",
    "ZapfDingbats",
];

/// Style suffixes also accepted after `Symbol` and `SymbolMT`.
const SYMBOL_SUFFIXES: [&str; 3] = [",Italic", ",Bold", ",BoldItalic"];

/// The widths in [`Metrics`] are in thousandths of the em.
const UNITS_PER_EM: f32 = 1000.0;

/// How many substitute faces there are, one per standard 14 font.
pub(super) const FACE_COUNT: usize = 14;

// ========================================================================
// Data Structures
// ========================================================================

/// What a missing font is known by: its `/BaseFont` and its descriptor.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FontRequest<'a> {
    /// The `/BaseFont` the file gives, which `name` may stand in for.
    pub(crate) base_font: &'a str,
    pub(crate) flags: i64,
    pub(crate) italic_angle: f64,
    pub(crate) name: &'a str,
    pub(crate) name_says: NameSays,
    pub(crate) weight: Option<f64>,
}

/// What a missing font's name is read for, beside its descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NameSays {
    /// Its family and style, as for a simple font.
    FamilyAndStyle,
    /// Its style alone, as for a CIDFont, whose family is read from its
    /// flags.
    Style,
}

/// One of the substitute faces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Face {
    Dingbats,
    Fixed(Style),
    Sans(Style),
    Serif(Style),
    Symbol,
}

/// A substitute face's advance widths, in thousandths of the em.
#[derive(Debug)]
pub(super) struct Metrics {
    /// Each code's width in the face's built-in encoding, 0 where it names
    /// no glyph.
    pub(super) by_code: [u16; CODE_COUNT],
    /// Each glyph's width by its name, sorted by name.
    pub(super) by_name: &'static [(&'static str, u16)],
}

/// The style of a face that has four.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Style {
    bold: bool,
    italic: bool,
}

// ========================================================================
// Matching
// ========================================================================

/// The CFF data of the substitute for a font that is not embedded.
pub(crate) fn substitute(request: &FontRequest<'_>) -> Option<&'static [u8]> {
    faces::load(Face::for_request(request))
}

/// The standard font that stands in for a font that is not embedded.
pub(crate) fn standard_font(request: &FontRequest<'_>) -> StandardFont {
    let styled = |style: Style, [plain, bold, italic, bold_italic]: [StandardFont; 4]| match (style.bold, style.italic)
    {
        (false, false) => plain,
        (true, false) => bold,
        (false, true) => italic,
        (true, true) => bold_italic,
    };
    match Face::for_request(request) {
        Face::Dingbats => StandardFont::ZapfDingbats,
        Face::Symbol => StandardFont::Symbol,
        Face::Fixed(style) => styled(
            style,
            [
                StandardFont::Courier,
                StandardFont::CourierBold,
                StandardFont::CourierOblique,
                StandardFont::CourierBoldOblique,
            ],
        ),
        Face::Sans(style) => styled(
            style,
            [
                StandardFont::Helvetica,
                StandardFont::HelveticaBold,
                StandardFont::HelveticaOblique,
                StandardFont::HelveticaBoldOblique,
            ],
        ),
        Face::Serif(style) => styled(
            style,
            [
                StandardFont::TimesRoman,
                StandardFont::TimesBold,
                StandardFont::TimesItalic,
                StandardFont::TimesBoldItalic,
            ],
        ),
    }
}

/// The encoding of the substitute for a font that is not embedded, where it
/// is not the standard one. The faces do not carry it themselves.
pub(crate) fn symbol_encoding(request: &FontRequest<'_>) -> Option<BaseEncoding> {
    match Face::for_request(request) {
        Face::Dingbats => Some(BaseEncoding::ZapfDingbats),
        Face::Symbol => Some(BaseEncoding::Symbol),
        Face::Fixed(_) | Face::Sans(_) | Face::Serif(_) => None,
    }
}

/// The CFF data of the stand-in for a font of a CJK collection that is not
/// embedded: Noto Serif CJK's Latin glyphs alone. Every such font draws
/// with that face, whatever its name and flags say.
pub(crate) fn cjk_latin() -> Option<&'static [u8]> {
    faces::load_cjk_latin()
}

/// Each code's advance, in ems, in the substitute for a font that is not
/// embedded: by the glyph `names` give it, else by the face's built-in
/// encoding, as a substitute program picks its glyphs.
pub(crate) fn substitute_widths(request: &FontRequest<'_>, names: Option<&GlyphNames>) -> Vec<Option<f32>> {
    let metrics = &METRICS[Face::for_request(request).slot()];
    let own_names = symbol_encoding(request).map(BaseEncoding::names);
    (0..CODE_COUNT)
        .map(|code| {
            let by_name = [names, own_names.as_ref()].into_iter().flatten().find_map(|names| {
                let name = names[code].as_deref()?;
                let index = metrics.by_name.binary_search_by(|(known, _)| known.cmp(&name)).ok()?;
                Some(metrics.by_name[index].1)
            });
            let width = by_name.or_else(|| Some(metrics.by_code[code]).filter(|&width| width != 0))?;
            // Scaled as a substitute program scales its advances.
            Some(f32::from(width) * UNITS_PER_EM.recip())
        })
        .collect()
}

impl Face {
    fn for_request(request: &FontRequest<'_>) -> Self {
        let name = strip_subset_tag(request.name);
        let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
        if name.contains("Dingbats") {
            return Self::Dingbats;
        }
        if name.starts_with("Symbol") {
            return Self::Symbol;
        }
        let style = Style {
            bold: has(&BOLD_WORDS)
                || request.flags & FLAG_FORCE_BOLD != 0
                || request.weight.is_some_and(|weight| weight >= BOLD_WEIGHT),
            italic: has(&ITALIC_WORDS) || request.flags & FLAG_ITALIC != 0 || request.italic_angle != 0.0,
        };
        let named = |words: &[&str]| request.name_says == NameSays::FamilyAndStyle && has(words);
        if named(&FIXED_WORDS) || request.flags & FLAG_FIXED_PITCH != 0 {
            Self::Fixed(style)
        } else if named(&SERIF_WORDS) || (request.flags & FLAG_SERIF != 0 && !name.contains("Sans")) {
            Self::Serif(style)
        } else {
            Self::Sans(style)
        }
    }

    /// The face's place in [`METRICS`] and in the embedded faces.
    fn slot(self) -> usize {
        let styled = |first: usize, style: Style| first + usize::from(style.bold) + 2 * usize::from(style.italic);
        match self {
            Self::Dingbats => 0,
            Self::Symbol => 1,
            Self::Fixed(style) => styled(2, style),
            Self::Sans(style) => styled(6, style),
            Self::Serif(style) => styled(10, style),
        }
    }
}

/// Whether `name`, spaces aside, is a standard 14 name or a known alias
/// for one. The whole name counts: a subset tag makes it
/// another font.
pub(crate) fn is_standard_name(name: &str) -> bool {
    let bare: String = name.chars().filter(|&letter| letter != ' ').collect();
    let symbol = ["Symbol", "SymbolMT"]
        .iter()
        .any(|base| bare.strip_prefix(base).is_some_and(|rest| SYMBOL_SUFFIXES.contains(&rest)));
    symbol || STANDARD_NAMES.contains(&bare.as_str())
}

/// `ABCDEF+Name` is `Name`.
fn strip_subset_tag(name: &str) -> &str {
    match name.as_bytes().get(..SUBSET_TAG_LEN) {
        Some([tag @ .., b'+']) if tag.iter().all(u8::is_ascii_uppercase) => &name[SUBSET_TAG_LEN..],
        Some(_) | None => name,
    }
}

// ========================================================================
// Faces
// ========================================================================

#[cfg(feature = "standard-fonts")]
mod faces {
    use super::{FACE_COUNT, Face};

    /// Each face's CFF data, in [`Face::slot`] order.
    pub(super) const DATA: [&[u8]; FACE_COUNT] = [
        include_bytes!("../../../../fonts/Dingbats.pfb"),
        include_bytes!("../../../../fonts/Symbol.pfb"),
        include_bytes!("../../../../fonts/Fixed.pfb"),
        include_bytes!("../../../../fonts/FixedBold.pfb"),
        include_bytes!("../../../../fonts/FixedItalic.pfb"),
        include_bytes!("../../../../fonts/FixedBoldItalic.pfb"),
        include_bytes!("../../../../fonts/Sans.pfb"),
        include_bytes!("../../../../fonts/SansBold.pfb"),
        include_bytes!("../../../../fonts/SansItalic.pfb"),
        include_bytes!("../../../../fonts/SansBoldItalic.pfb"),
        include_bytes!("../../../../fonts/Serif.pfb"),
        include_bytes!("../../../../fonts/SerifBold.pfb"),
        include_bytes!("../../../../fonts/SerifItalic.pfb"),
        include_bytes!("../../../../fonts/SerifBoldItalic.pfb"),
    ];

    #[expect(clippy::unnecessary_wraps, reason = "the build without the feature has no face to return")]
    pub(super) fn load(face: Face) -> Option<&'static [u8]> {
        Some(DATA[face.slot()])
    }

    #[expect(clippy::unnecessary_wraps, reason = "the build without the feature has no face to return")]
    pub(super) fn load_cjk_latin() -> Option<&'static [u8]> {
        Some(include_bytes!("../../../../fonts/CjkLatinSerif.cff"))
    }
}

#[cfg(not(feature = "standard-fonts"))]
mod faces {
    use super::Face;

    pub(super) fn load(_face: Face) -> Option<&'static [u8]> {
        None
    }

    pub(super) fn load_cjk_latin() -> Option<&'static [u8]> {
        None
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    #[cfg(feature = "standard-fonts")]
    use std::fmt::Write;

    #[cfg(feature = "standard-fonts")]
    use bytes::Bytes;
    #[cfg(feature = "standard-fonts")]
    use skrifa::raw::ps::cff::CffFontRef;

    use super::*;
    #[cfg(feature = "standard-fonts")]
    use crate::internal::content::font::program::Program;

    /// Set to write `metrics.rs` from the faces instead of checking it.
    #[cfg(feature = "standard-fonts")]
    const WRITE_METRICS: &str = "PDFTY_WRITE_METRICS";

    /// The faces' names, in [`Face::slot`] order.
    #[cfg(feature = "standard-fonts")]
    const FACE_NAMES: [&str; FACE_COUNT] = [
        "ZapfDingbats",
        "Symbol",
        "Courier",
        "Courier-Bold",
        "Courier-Oblique",
        "Courier-BoldOblique",
        "Helvetica",
        "Helvetica-Bold",
        "Helvetica-Oblique",
        "Helvetica-BoldOblique",
        "Times-Roman",
        "Times-Bold",
        "Times-Italic",
        "Times-BoldItalic",
    ];

    /// The most numbers or pairs written on one line of `metrics.rs`.
    #[cfg(feature = "standard-fonts")]
    const ITEMS_PER_LINE: usize = 16;

    /// The source of `metrics.rs`, read from the embedded faces.
    #[cfg(feature = "standard-fonts")]
    fn metrics_source() -> String {
        let mut out = String::from(
            "//! The standard 14 fonts' advance widths, built in so text advances as\n\
             //! it would with the substitute faces when the `standard-fonts` feature\n\
             //! leaves them out. Generated from the faces by `PDFTY_WRITE_METRICS=1\n\
             //! cargo test -p pdfty --features standard-fonts metrics`; do not edit by hand.\n\n\
             use crate::internal::content::font::standard::{FACE_COUNT, Metrics};\n\n\
             /// Each face's widths, in the order of the embedded faces.\n\
             pub(super) const METRICS: [Metrics; FACE_COUNT] = [\n",
        );
        let width = |program: &Program, glyph: u32| {
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "widths are whole thousandths")]
            program.advance(glyph).map_or(0, |advance| (advance * UNITS_PER_EM).round() as u16)
        };
        for (data, name) in faces::DATA.iter().zip(FACE_NAMES) {
            let program = Program::Cff(Bytes::from_static(data));
            let font = CffFontRef::new_cff(data, 0, None).unwrap();
            let mut by_name: Vec<(String, u16)> = font
                .charset()
                .unwrap()
                .iter()
                .filter_map(|(glyph, sid)| {
                    let name = String::from_utf8(font.string(sid)?.to_vec()).ok()?;
                    (name != ".notdef").then(|| (name, width(&program, glyph.to_u32())))
                })
                .collect();
            by_name.sort();
            by_name.dedup_by(|a, b| a.0 == b.0);
            let by_code: Vec<u16> = (0..=u8::MAX)
                .map(|code| {
                    program.builtin_glyph(code).filter(|&glyph| glyph != 0).map_or(0, |glyph| width(&program, glyph))
                })
                .collect();
            writeln!(out, "    // {name}\n    Metrics {{\n        by_code: [").unwrap();
            for line in by_code.chunks(ITEMS_PER_LINE) {
                let items: Vec<String> = line.iter().map(u16::to_string).collect();
                writeln!(out, "            {},", items.join(", ")).unwrap();
            }
            writeln!(out, "        ],\n        by_name: &[").unwrap();
            for line in by_name.chunks(ITEMS_PER_LINE / 2) {
                let items: Vec<String> = line.iter().map(|(name, width)| format!("({name:?}, {width})")).collect();
                writeln!(out, "            {},", items.join(", ")).unwrap();
            }
            out.push_str("        ],\n    },\n");
        }
        out.push_str("];\n");
        out
    }

    #[cfg(feature = "standard-fonts")]
    #[test]
    fn test_metrics_match_the_faces() {
        let source = metrics_source();
        if std::env::var_os(WRITE_METRICS).is_some() {
            std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/internal/content/font/metrics.rs"), &source)
                .unwrap();
        }
        assert!(source == include_str!("metrics.rs"), "metrics.rs is stale: run with {WRITE_METRICS}=1");
    }

    #[test]
    fn test_substitute_widths_follow_the_names_then_the_built_in_encoding() {
        let request = |name| FontRequest {
            base_font: name,
            flags: 0,
            italic_angle: 0.0,
            name,
            name_says: NameSays::FamilyAndStyle,
            weight: None,
        };
        let mut names: GlyphNames = vec![None; CODE_COUNT];
        names[usize::from(b'H')] = Some("H".into());
        names[usize::from(b'i')] = Some("i".into());
        names[usize::from(b'x')] = Some("nosuchglyph".into());
        let em = |thousandths: f32| Some(thousandths * UNITS_PER_EM.recip());
        let widths = substitute_widths(&request("Helvetica"), Some(&names));
        assert_eq!(widths[usize::from(b'H')], em(722.0));
        assert_eq!(widths[usize::from(b'i')], em(222.0));
        // A name the face lacks falls back to its built-in encoding: x.
        assert_eq!(widths[usize::from(b'x')], em(500.0));
        // The symbol fonts have encodings of their own: `4` is a check mark
        // and `a` an alpha, whatever the file names them.
        let dingbats = substitute_widths(&request("ZapfDingbats"), None);
        assert_eq!(dingbats[usize::from(b'4')], em(846.0));
        assert_eq!(substitute_widths(&request("Symbol"), Some(&names))[usize::from(b'a')], em(631.0));
        // Courier is fixed pitch; the built-in encoding has no code 1.
        let courier = substitute_widths(&request("Courier"), None);
        assert_eq!(courier[usize::from(b'W')], em(600.0));
        assert_eq!(courier[1], None);
    }

    fn face(name: &str, flags: i64) -> Face {
        Face::for_request(&FontRequest {
            base_font: "",
            flags,
            italic_angle: 0.0,
            name,
            name_says: NameSays::FamilyAndStyle,
            weight: None,
        })
    }

    #[test]
    fn test_common_names_find_their_face() {
        let style = |bold, italic| Style { bold, italic };
        assert_eq!(face("Helvetica", 0), Face::Sans(style(false, false)));
        assert_eq!(face("Arial,BoldItalic", 0), Face::Sans(style(true, true)));
        assert_eq!(face("Times-Roman", 0), Face::Serif(style(false, false)));
        assert_eq!(face("TimesNewRomanPS-BoldMT", 0), Face::Serif(style(true, false)));
        assert_eq!(face("ABCDEF+CourierNewPSMT", 0), Face::Fixed(style(false, false)));
        assert_eq!(face("Unknown", FLAG_SERIF | FLAG_ITALIC), Face::Serif(style(false, true)));
        assert_eq!(face("ZapfDingbats", 0), Face::Dingbats);
        assert_eq!(face("Symbol", 0), Face::Symbol);
    }

    #[test]
    fn test_standard_names_are_matched_whole_with_spaces_ignored() {
        assert!(is_standard_name("Times New Roman,Bold"));
        assert!(is_standard_name("SymbolMT,BoldItalic"));
        assert!(!is_standard_name("ABCDEF+Arial"));
        assert!(!is_standard_name("Arial Narrow"));
        assert!(!is_standard_name("Symbol,Oblique"));
    }

    #[test]
    fn test_cid_font_family_comes_from_flags_alone() {
        let request = |flags| FontRequest {
            base_font: "",
            flags,
            italic_angle: 0.0,
            name: "TimesNewRomanPS-BoldMT",
            name_says: NameSays::Style,
            weight: None,
        };
        let bold = Style { bold: true, italic: false };
        assert_eq!(Face::for_request(&request(0)), Face::Sans(bold));
        assert_eq!(Face::for_request(&request(FLAG_SERIF)), Face::Serif(bold));
    }

    #[cfg(feature = "standard-fonts")]
    #[test]
    fn test_every_face_parses() {
        for name in ["Courier", "Courier-Bold", "Helvetica-Oblique", "Times-BoldItalic", "Symbol", "ZapfDingbats"] {
            let request = FontRequest {
                base_font: name,
                flags: 0,
                italic_angle: 0.0,
                name,
                name_says: NameSays::FamilyAndStyle,
                weight: None,
            };
            let data = substitute(&request).unwrap();
            let font = skrifa::raw::ps::cff::CffFontRef::new_cff(data, 0, None).unwrap();
            assert!(font.num_glyphs() > 100, "{name}");
        }
    }
}
