//! The committed seeds whose layout is [`Parts`]' own: written from here, so
//! that a change to the layout cannot leave them behind.

use super::Parts;

// ========================================================================
// Constants
// ========================================================================

/// A small TrueType program, short since every other share is padded to it.
const TRUETYPE: &[u8] = include_bytes!("../../crates/pdfty/tests/fonts/NotoSansKernLiga.ttf");

/// A bare CFF program.
const CFF: &[u8] = include_bytes!("../../crates/pdfty/fonts/CjkLatinSerif.cff");

const CONTENT: &[u8] = b"BT /F1 12 Tf 10 20 Td (Hello) Tj ET
0 0 1 rg 10 10 50 50 re f
q 1 0 0 1 5 5 cm 0 0 1 RG 2 w 10 10 m 20 20 l S Q
";

const ENCODING: &[u8] = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
1 begincodespacerange
<00> <FF>
endcodespacerange
1 begincidrange
<00> <FF> 0
endcidrange
endcmap CMapName currentdict /CMap defineresource pop end end
";

const TO_UNICODE: &[u8] = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
1 begincodespacerange
<00> <FF>
endcodespacerange
1 beginbfchar
<41> <0041>
endbfchar
1 beginbfrange
<61> <63> <0061>
endbfrange
endcmap CMapName currentdict /CMap defineresource pop end end
";

/// One number in, a color of three out.
const FUNCTION: &[u8] = b"{ dup dup mul sqrt exch 1 exch sub dup 2 div }";

/// A Type 3 glyph's procedure.
const PROCEDURE: &[u8] = b"500 0 d0 0 0 400 400 re f";

/// The font choices: a Type 1 font holding CFF data, a TrueType, a
/// composite and a Type 3 one, and a Type 1 font as Adobe's format has it.
const TYPE1C: u8 = 0;
const TRUE_TYPE: u8 = 1;
const TYPE0: u8 = 2;
const TYPE3: u8 = 3;
const TYPE1: u8 = 4;

/// The clear text of a Type 1 font, up to its encrypted part.
const TYPE1_CLEAR: &[u8] = b"%!PS-AdobeFont-1.0: FuzzFont
/FontName /FuzzFont def
/FontType 1 def
/FontMatrix [0.001 0 0 0.001 0 0] readonly def
/Encoding StandardEncoding def
/FontBBox {0 0 500 400} readonly def
currentdict end
currentfile eexec
";

/// A square as a Type 1 charstring: 500 wide, its sides 400 long.
const SQUARE: &[u8] = &[
    139, 248, 136, 13, // 0 500 hsbw
    139, 139, 21, // 0 0 rmoveto
    248, 36, 139, 5, // 400 0 rlineto
    139, 248, 36, 5, // 0 400 rlineto
    252, 36, 139, 5, // -400 0 rlineto
    9, 14, // closepath endchar
];

/// The Type 1 cipher: its keys for the private part and for a charstring,
/// its constants, and the bytes it discards at the start.
const EEXEC_KEY: u16 = 55665;
const CHARSTRING_KEY: u16 = 4330;
const CIPHER_C1: u16 = 52845;
const CIPHER_C2: u16 = 22719;
const CIPHER_PREFIX: [u8; 4] = [0; 4];

/// The choices of an axial shading and of a PostScript function.
const AXIAL: u8 = 1;
const POSTSCRIPT: u8 = 3;

// ========================================================================
// Data Structures
// ========================================================================

/// A seed: where it lies under `fuzz/seeds`, and its bytes.
#[derive(Debug)]
pub struct Seed {
    /// The whole input.
    pub data: Vec<u8>,
    /// The target's directory and the file's name.
    pub path: &'static str,
}

// ========================================================================
// Functions
// ========================================================================

/// Every seed written from here.
#[must_use]
pub fn built_seeds() -> Vec<Seed> {
    let base = Parts { choices: choices(TYPE3), content: CONTENT, program: PROCEDURE, ..Parts::default() };
    let type0 = Parts { choices: choices(TYPE0), encoding: ENCODING, to_unicode: TO_UNICODE, ..base };
    let truetype = Parts { choices: choices(TRUE_TYPE), program: TRUETYPE, to_unicode: TO_UNICODE, ..base };
    let cff = Parts { choices: choices(TYPE1C), program: CFF, to_unicode: TO_UNICODE, ..Parts::default() };
    let program = type1_program();
    let type1 = Parts { choices: choices(TYPE1), program: &program, to_unicode: TO_UNICODE, ..Parts::default() };
    vec![
        Seed { data: Parts { function: FUNCTION, ..base }.join(), path: "draw/postscript-function" },
        Seed { data: type0.join(), path: "draw/tounicode-cmap" },
        Seed { data: truetype.join(), path: "draw/truetype-program" },
        Seed { data: cff.join_font(), path: "font/cff-program" },
        Seed { data: type1.join_font(), path: "font/type1-program" },
        // No function, so no shading paints over what the content draws.
        Seed { data: base.join(), path: "rasterize/content-stream" },
    ]
}

/// The choice bytes of a page with a font of `font_kind` and an axial
/// shading colored by a PostScript function.
fn choices(font_kind: u8) -> [u8; 10] {
    [font_kind, 0, 0, 0, 0, 0, AXIAL, POSTSCRIPT, 0, 0]
}

/// A Type 1 font whose `A`, `b` and `c` are squares.
fn type1_program() -> Vec<u8> {
    let glyph = encrypt(SQUARE, CHARSTRING_KEY);
    let mut private = b"dup /Private 8 dict dup begin\n/lenIV 4 def\n2 index /CharStrings 4 dict dup begin\n".to_vec();
    for name in [".notdef", "A", "b", "c"] {
        private.extend_from_slice(format!("/{name} {} RD ", glyph.len()).as_bytes());
        private.extend_from_slice(&glyph);
        private.extend_from_slice(b" ND\n");
    }
    private.extend_from_slice(b"end\nend\nmark currentfile closefile\n");
    [TYPE1_CLEAR, &encrypt(&private, EEXEC_KEY)].concat()
}

/// `plain` under the Type 1 cipher with `key`.
fn encrypt(plain: &[u8], mut key: u16) -> Vec<u8> {
    CIPHER_PREFIX
        .iter()
        .chain(plain)
        .map(|&byte| {
            let [high, _] = key.to_be_bytes();
            let cipher = byte ^ high;
            key = u16::from(cipher).wrapping_add(key).wrapping_mul(CIPHER_C1).wrapping_add(CIPHER_C2);
            cipher
        })
        .collect()
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use pdfty::color::Rgba;
    use pdfty::render::{RenderOptions, render_page};

    use super::*;
    use crate::page;

    #[test]
    fn test_committed_seeds_are_the_ones_built_here() {
        let seeds = Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds");
        for seed in built_seeds() {
            let committed = fs::read(seeds.join(seed.path)).unwrap_or_default();
            assert!(committed == seed.data, "{}: run `cargo run --example write_seeds` in fuzz/", seed.path);
        }
    }

    #[test]
    fn test_font_programs_in_the_seeds_are_read_not_replaced() {
        let white = Rgba { a: 1.0, b: 1.0, g: 1.0, r: 1.0 };
        let pixels = |parts: &Parts<'_>| {
            let (store, page) = page(parts);
            render_page(&store, &page, &RenderOptions { background: white, dpi: 72.0 }).expect("the page renders").data
        };
        for seed in built_seeds().iter().filter(|seed| seed.path.ends_with("-program")) {
            let parts =
                if seed.path.starts_with("font/") { Parts::split_font(&seed.data) } else { Parts::split(&seed.data) };
            let without = Parts { program: b"", ..parts };
            assert!(pixels(&parts) != pixels(&without), "{}: a substitute drew", seed.path);
        }
    }

    #[test]
    fn test_a_part_joined_is_split_back_out_at_its_place() {
        let parts = Parts { content: b"content", function: b"{ function }", image: b"image", ..Parts::default() };
        let input = parts.join();
        let split = Parts::split(&input);
        assert_eq!(split.content.trim_ascii_end(), parts.content);
        assert_eq!(split.function.trim_ascii_end(), parts.function);
        assert_eq!(split.image.trim_ascii_end(), parts.image);
        let font = Parts { encoding: b"encoding", program: b"font program", to_unicode: b"cmap", ..Parts::default() };
        let input = font.join_font();
        let split = Parts::split_font(&input);
        assert_eq!(split.encoding.trim_ascii_end(), font.encoding);
        assert_eq!(split.program.trim_ascii_end(), font.program);
        assert_eq!(split.to_unicode.trim_ascii_end(), font.to_unicode);
    }
}
