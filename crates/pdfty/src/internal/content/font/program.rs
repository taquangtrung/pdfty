//! Embedded font programs: Type 1, bare CFF, and TrueType or OpenType.
//!
//! The tables and charstrings are read by `read-fonts` and `skrifa`; this
//! module picks the program a font descriptor holds and answers what the
//! PDF font layer asks: which glyph a name or code selects, its outline
//! and its advance, all in text space, where 1 is the font size.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;

use crate::internal::core::error::{Error, Result};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Stream};
use bytes::Bytes;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, Engine, HintingInstance, HintingOptions, OutlinePen, Target};
use skrifa::raw::TableProvider;
use skrifa::raw::ps::Sid;
use skrifa::raw::ps::cff::CffFontRef;
use skrifa::raw::ps::type1::Type1Font;
use skrifa::raw::tables::cmap::{CmapSubtable, PlatformId};
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};

use crate::internal::content::font::encoding::{GlyphNames, unicode_for_name};
use crate::internal::content::font::type1_guard::is_parsable_in_time;
use crate::internal::content::interp::Path;
use crate::internal::content::ops::{Curve, Point};
use crate::internal::content::stream::decode_counted;

// ========================================================================
// Constants
// ========================================================================

/// The name of the glyph drawn for a code that has none.
const NOTDEF_NAME: &str = ".notdef";

/// The units per em of a PostScript font whose matrix says nothing else.
/// The pixels per em a font that needs its hinting is hinted at.
const HINTED_PPEM: f32 = 1000.0;
const POSTSCRIPT_UNITS_PER_EM: f32 = 1000.0;

/// The units per em the OpenType specification allows.
const UNITS_PER_EM_RANGE: std::ops::RangeInclusive<u16> = 16..=16384;

/// Where `indexToLocFormat` lies in a `head` table, and the value that
/// marks `loca` offsets long.
const LOCA_FORMAT_OFFSET: usize = 50;
const LONG_LOCA: i16 = 1;

/// The table directory's layout: a 12 byte header, then 16 byte records
/// whose table offset and length lie 8 and 12 bytes in.
const TABLE_DIRECTORY_HEADER: usize = 12;
const TABLE_RECORD_SIZE: usize = 16;
const RECORD_OFFSET: usize = 8;
const RECORD_LENGTH: usize = 12;

/// Tables start on four-byte boundaries.
const TABLE_ALIGNMENT: usize = 4;

/// How many times its size a `glyf` table rebuilt in order may grow, where
/// glyphs share data, before the program is left as it is.
const MAX_GLYF_GROWTH: usize = 4;

/// The `(3, 0)` symbol cmap maps codes into this page, or the next two.
const SYMBOL_PAGES: [u32; 4] = [0, 0xF000, 0xF100, 0xF200];

/// Encoding ids of the cmap subtables PDF uses.
const WINDOWS_SYMBOL: u16 = 0;
const WINDOWS_UNICODE_BMP: u16 = 1;
const UNICODE_V1: u16 = 0;
const UNICODE_BMP: u16 = 3;
const MAC_ROMAN: u16 = 0;

/// A quadratic control point sits two thirds of the way to the cubic ones.
const QUAD_TO_CUBIC: f32 = 2.0 / 3.0;

// ========================================================================
// Data Structures
// ========================================================================

/// A font program from a font descriptor.
pub(crate) enum Program {
    /// `/FontFile3` with `/Subtype /Type1C`, or a substitute for a font
    /// that is not embedded: a bare CFF font.
    Cff(Bytes),
    /// `/FontFile2`, or `/FontFile3` with `/Subtype /OpenType`.
    Sfnt(Bytes),
    /// `/FontFile`: a Type 1 font.
    Type1(Box<Type1Font>),
}

/// Collects an outline into a [`Path`], scaled into text space.
struct GlyphPen {
    current: Point,
    path: Path,
    scale: f32,
}

// ========================================================================
// Program
// ========================================================================

impl Program {
    /// The program in `descriptor`, or `None` if it has none or it cannot
    /// be read; the bytes decoded are added to `decoded`.
    pub(crate) fn load(store: &Store, descriptor: &Dictionary, decoded: &Cell<usize>) -> Result<Option<Self>> {
        for key in [&b"FontFile"[..], b"FontFile2", b"FontFile3"] {
            let Some(file) = store.get_key(descriptor, key)? else { continue };
            let Ok(stream) = file.as_stream() else { continue };
            let data = match decode_counted(store, stream, decoded) {
                Ok(data) => data,
                Err(error @ (Error::Limit(_) | Error::Cancelled)) => return Err(error),
                Err(_) => return Ok(None),
            };
            return Ok(Self::from_data(store, key, stream, &data));
        }
        Ok(None)
    }

    fn from_data(store: &Store, key: &[u8], stream: &Stream, data: &Bytes) -> Option<Self> {
        let subtype = store.get_key(&stream.dict, b"Subtype").ok().flatten();
        let subtype = subtype.as_deref().and_then(|subtype| subtype.as_name().ok()).map(<[u8]>::to_vec);
        // Some files label a program wrongly, so each kind is checked by
        // parsing it, the labeled kind first.
        match (key, subtype.as_deref()) {
            (b"FontFile", _) => Self::type1(data).or_else(|| Self::sfnt(data)),
            (b"FontFile3", Some(b"Type1C" | b"CIDFontType0C")) => Self::cff(data).or_else(|| Self::sfnt(data)),
            _ => Self::sfnt(data)
                .or_else(|| Self::headless_cff(data))
                .or_else(|| Self::cff(data))
                .or_else(|| Self::type1(data)),
        }
    }

    /// The program as a Type 1 font reads it: an OpenType program holding
    /// CFF data becomes that CFF data, whose glyph names and encoding a
    /// Type 1 font selects glyphs by, rather than the sfnt's cmaps.
    #[must_use]
    pub(crate) fn for_type1(self) -> Self {
        let Self::Sfnt(data) = &self else { return self };
        let cff = FontRef::new(data).ok().and_then(|font| font.table_data(Tag::new(b"CFF ")));
        cff.and_then(|table| Self::cff(&Bytes::copy_from_slice(table.as_bytes()))).unwrap_or(self)
    }

    /// A program a caller's font source gave for a missing font: an
    /// OpenType font holding CFF data becomes that CFF data, whose glyphs
    /// are picked by name as the built-in substitutes' are.
    pub(crate) fn provided(data: &Bytes) -> Option<Self> {
        Self::sfnt(data).map(Self::for_type1).or_else(|| Self::cff(data)).or_else(|| Self::type1(data))
    }

    fn type1(data: &Bytes) -> Option<Self> {
        if !is_parsable_in_time(data) {
            return None;
        }
        Type1Font::new(data).ok().map(|font| Self::Type1(Box::new(font)))
    }

    fn cff(data: &Bytes) -> Option<Self> {
        CffFontRef::new_cff(data, 0, None).ok().map(|_| Self::Cff(data.clone()))
    }

    /// An sfnt program, unless its units per em are missing or out of
    /// range, a sign of a damaged table whose glyphs would come out at any
    /// size, or no outline tables lie whole within it: a program cut short
    /// that FreeType gives up on, so a substitute draws instead.
    fn sfnt(data: &Bytes) -> Option<Self> {
        let font = FontRef::new(data).ok()?;
        let units = font.head().ok()?.units_per_em();
        let has = |tag: &[u8; 4]| font.table_data(Tag::new(tag)).is_some();
        let outlined = (has(b"glyf") && has(b"loca")) || has(b"CFF ") || has(b"CFF2");
        if !(outlined && UNITS_PER_EM_RANGE.contains(&units)) {
            return None;
        }
        Some(Self::Sfnt(repaired_glyf(&font, data).map_or_else(|| data.clone(), Bytes::from)))
    }

    /// The CFF data of an OpenType program without a `head` table, which
    /// `sfnt` refuses: the CFF carries its own matrix, and MuPDF draws it.
    fn headless_cff(data: &Bytes) -> Option<Self> {
        let font = FontRef::new(data).ok()?;
        if font.table_data(Tag::new(b"head")).is_some() {
            return None;
        }
        Self::cff(&Bytes::copy_from_slice(font.table_data(Tag::new(b"CFF "))?.as_bytes()))
    }

    // --------------------------------------------------------------------
    // Glyph selection
    // --------------------------------------------------------------------

    /// The glyph the font program's own encoding gives `code`.
    pub(crate) fn builtin_glyph(&self, code: u8) -> Option<u32> {
        match self {
            Self::Cff(data) => CffFontRef::new_cff(data, 0, None).ok()?.encoding()?.map(code).map(GlyphId::to_u32),
            Self::Sfnt(_) => None,
            Self::Type1(font) => font.encoding()?.map(code).map(GlyphId::to_u32),
        }
    }

    /// The name of the glyph the font program's own encoding gives each
    /// code; `None` for an sfnt program, or one without names.
    pub(crate) fn builtin_names(&self) -> Option<GlyphNames> {
        let names: HashMap<u32, String> = match self {
            Self::Cff(data) => {
                let font = CffFontRef::new_cff(data, 0, None).ok()?;
                font.encoding()?;
                let charset = font.charset()?;
                charset
                    .iter()
                    .filter_map(|(glyph, sid)| {
                        Some((glyph.to_u32(), String::from_utf8_lossy(font.string(sid)?).into_owned()))
                    })
                    .collect()
            }
            Self::Sfnt(_) => return None,
            Self::Type1(font) => {
                font.encoding()?;
                font.glyph_names().map(|(glyph, name)| (glyph.to_u32(), name.to_owned())).collect()
            }
        };
        let name = |code| names.get(&self.builtin_glyph(code)?).filter(|name| *name != NOTDEF_NAME).cloned();
        Some((0..=u8::MAX).map(|code| name(code).map(Cow::Owned)).collect())
    }

    /// The glyph named `name`.
    pub(crate) fn glyph_by_name(&self, name: &str) -> Option<u32> {
        match self {
            Self::Cff(data) => {
                let font = CffFontRef::new_cff(data, 0, None).ok()?;
                let charset = font.charset()?;
                charset
                    .iter()
                    .find(|&(_, sid): &(GlyphId, Sid)| font.string(sid) == Some(name.as_bytes()))
                    .map(|(glyph, _)| glyph.to_u32())
            }
            Self::Sfnt(data) => {
                let font = FontRef::new(data).ok()?;
                let post = font.post().ok()?;
                (0..font.maxp().ok()?.num_glyphs())
                    .find(|&glyph| post.glyph_name(glyph.into()) == Some(name))
                    .map(u32::from)
            }
            Self::Type1(font) => font.glyph_names().find(|&(_, glyph)| glyph == name).map(|(glyph, _)| glyph.to_u32()),
        }
    }

    /// Each glyph of a CFF program by the Unicode value its name stands
    /// for, the first glyph winning; empty for other programs, which no
    /// substitute is.
    pub(crate) fn glyphs_by_unicode(&self) -> HashMap<u32, u32> {
        let mut glyphs = HashMap::new();
        let Self::Cff(data) = self else { return glyphs };
        let Ok(font) = CffFontRef::new_cff(data, 0, None) else { return glyphs };
        let Some(charset) = font.charset() else { return glyphs };
        for (glyph, sid) in charset.iter() {
            let name = font.string(sid).and_then(|name| std::str::from_utf8(name).ok());
            if let Some(unicode) = name.and_then(unicode_for_name) {
                glyphs.entry(unicode).or_insert(glyph.to_u32());
            }
        }
        glyphs
    }

    /// The glyph of each CID of a CID-keyed CFF program, from its charset;
    /// `None` for any other program, whose glyphs are their CIDs.
    pub(crate) fn cid_glyphs(&self) -> Option<HashMap<u32, u32>> {
        let Self::Cff(data) = self else { return None };
        let font = CffFontRef::new_cff(data, 0, None).ok()?;
        if !font.is_cid() {
            return None;
        }
        let charset = font.charset()?;
        Some(charset.iter().map(|(glyph, cid): (GlyphId, Sid)| (u32::from(cid.to_u16()), glyph.to_u32())).collect())
    }

    /// The glyph a cmap subtable maps `code` to, for TrueType and OpenType
    /// programs: `platform` 3 with `encoding` 1 maps Unicode, 3 with 0 maps
    /// symbol codes, 1 with 0 maps Mac Roman codes.
    pub(crate) fn cmap_glyph(&self, platform: PlatformId, encoding: u16, code: u32) -> Option<u32> {
        let Self::Sfnt(data) = self else { return None };
        let font = FontRef::new(data).ok()?;
        let cmap = font.cmap().ok()?;
        let record = cmap
            .encoding_records()
            .iter()
            .find(|record| record.platform_id() == platform && record.encoding_id() == encoding)?;
        let subtable: CmapSubtable<'_> = record.subtable(cmap.offset_data()).ok()?;
        let codes: &[u32] =
            if platform == PlatformId::Windows && encoding == WINDOWS_SYMBOL { &SYMBOL_PAGES } else { &[0] };
        codes
            .iter()
            .find_map(|page| subtable.map_codepoint(page + code))
            .map(GlyphId::to_u32)
            .filter(|&glyph| glyph != 0)
    }

    /// The glyph a symbolic TrueType font gives `code`: through its symbol
    /// cmap, then its Mac Roman cmap, then a Unicode cmap if neither exists.
    pub(crate) fn symbolic_glyph(&self, code: u8) -> Option<u32> {
        let code = u32::from(code);
        self.cmap_glyph(PlatformId::Windows, WINDOWS_SYMBOL, code)
            .or_else(|| self.cmap_glyph(PlatformId::Macintosh, MAC_ROMAN, code))
            .or_else(|| self.cmap_glyph(PlatformId::Unicode, UNICODE_V1, code))
            .or_else(|| self.unicode_glyph(code))
    }

    /// The glyph a Unicode cmap gives `unicode`.
    pub(crate) fn unicode_glyph(&self, unicode: u32) -> Option<u32> {
        self.cmap_glyph(PlatformId::Windows, WINDOWS_UNICODE_BMP, unicode)
            .or_else(|| self.cmap_glyph(PlatformId::Unicode, UNICODE_BMP, unicode))
    }

    /// Whether this is a TrueType or OpenType program, whose glyphs PDF
    /// selects through cmaps rather than names.
    pub(crate) fn is_sfnt(&self) -> bool {
        matches!(self, Self::Sfnt(_))
    }

    // --------------------------------------------------------------------
    // Outlines and metrics
    // --------------------------------------------------------------------

    /// The outline of `glyph` in text space, or `None` if it has none.
    pub(crate) fn outline(&self, glyph: u32) -> Option<Path> {
        let glyph_id = GlyphId::new(glyph);
        match self {
            Self::Cff(data) => {
                let font = CffFontRef::new_cff(data, 0, None).ok()?;
                let subfont = font.subfont(font.subfont_index(glyph_id).unwrap_or(0), &[]).ok()?;
                let mut pen = GlyphPen::new(postscript_scale(font.upem()));
                font.draw(&subfont, glyph_id, &[], None, &mut pen).ok()?;
                Some(pen.path)
            }
            Self::Sfnt(data) => {
                let font = FontRef::new(data).ok()?;
                let units = f32::from(font.head().ok()?.units_per_em().max(1));
                let mut pen = GlyphPen::new(1.0 / units);
                let glyphs = font.outline_glyphs();
                let glyph = glyphs.get(glyph_id)?;
                // Some fonts place their strokes with hinting instructions
                // (FreeType's "tricky" fonts). They are hinted at a size
                // fine enough that the rounding barely shows.
                let options = HintingOptions { engine: Engine::Interpreter, target: Target::Mono };
                let hinter = glyphs
                    .require_interpreter()
                    .then(|| {
                        HintingInstance::new(&glyphs, Size::new(HINTED_PPEM), LocationRef::default(), options).ok()
                    })
                    .flatten();
                match &hinter {
                    Some(hinter) => {
                        pen = GlyphPen::new(1.0 / HINTED_PPEM);
                        glyph.draw(DrawSettings::hinted(hinter, false), &mut pen).ok()?
                    }
                    None => {
                        glyph.draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut pen).ok()?
                    }
                };
                Some(pen.path)
            }
            Self::Type1(font) => {
                let mut pen = GlyphPen::new(postscript_scale(font.upem()));
                font.draw(glyph_id, None, &mut pen).ok()?;
                Some(pen.path)
            }
        }
    }

    /// The advance of `glyph` in text space, for a font with no `/Widths`.
    pub(crate) fn advance(&self, glyph: u32) -> Option<f32> {
        let glyph_id = GlyphId::new(glyph);
        match self {
            Self::Cff(data) => {
                let font = CffFontRef::new_cff(data, 0, None).ok()?;
                let subfont = font.subfont(font.subfont_index(glyph_id).unwrap_or(0), &[]).ok()?;
                let advance = font.draw(&subfont, glyph_id, &[], None, &mut GlyphPen::new(0.0)).ok()??;
                Some(advance * postscript_scale(font.upem()))
            }
            Self::Sfnt(data) => {
                let font = FontRef::new(data).ok()?;
                let units = f32::from(font.head().ok()?.units_per_em().max(1));
                let advance = font.glyph_metrics(Size::unscaled(), LocationRef::default()).advance_width(glyph_id)?;
                Some(advance / units)
            }
            Self::Type1(font) => {
                let advance = font.draw(glyph_id, None, &mut GlyphPen::new(0.0)).ok()??;
                Some(advance * postscript_scale(font.upem()))
            }
        }
    }
}

#[expect(clippy::cast_precision_loss, reason = "units per em are small")]
fn postscript_scale(units_per_em: i32) -> f32 {
    1.0 / if units_per_em > 0 { units_per_em as f32 } else { POSTSCRIPT_UNITS_PER_EM }
}

// ========================================================================
// GlyphPen
// ========================================================================

impl GlyphPen {
    fn new(scale: f32) -> Self {
        Self { current: Point::default(), path: Path::default(), scale }
    }

    fn point(&self, x: f32, y: f32) -> Point {
        Point { x: x * self.scale, y: y * self.scale }
    }
}

impl OutlinePen for GlyphPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.current = self.point(x, y);
        self.path.move_to(self.current);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.current = self.point(x, y);
        self.path.line_to(self.current);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (start, control, end) = (self.current, self.point(cx0, cy0), self.point(x, y));
        let toward = |from: Point| Point {
            x: from.x + QUAD_TO_CUBIC * (control.x - from.x),
            y: from.y + QUAD_TO_CUBIC * (control.y - from.y),
        };
        self.path.curve_to(Curve { control1: toward(start), control2: toward(end), end });
        self.current = end;
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let end = self.point(x, y);
        self.path.curve_to(Curve { control1: self.point(cx0, cy0), control2: self.point(cx1, cy1), end });
        self.current = end;
    }

    fn close(&mut self) {
        self.path.close();
    }
}

// ========================================================================
// Repairs
// ========================================================================

/// `data`, a TrueType program, with its `glyf` outlines made readable as
/// FreeType reads them, or `None` where they already are. FreeType reads
/// `loca` offsets as long for any format but 0, and `skrifa` only for 1, so
/// another format becomes 1. And a glyph whose `loca` entry lies past the
/// next one's runs, in FreeType, on through the `glyf` table; `skrifa`
/// finds no glyph there, so the outlines are copied out in order, each up
/// to the next glyph's start in the table.
fn repaired_glyf(font: &FontRef<'_>, data: &[u8]) -> Option<Vec<u8>> {
    let format = font.head().ok()?.index_to_loc_format();
    let glyf = font.table_data(Tag::new(b"glyf"))?;
    let loca = font.loca(Some(format != 0)).ok()?;
    if loca.all_offsets_are_ascending() {
        if matches!(format, 0 | LONG_LOCA) {
            return None;
        }
        let mut fixed = data.to_vec();
        set_long_loca(font, &mut fixed)?;
        return Some(fixed);
    }
    let glyf = glyf.as_bytes();
    // `len` counts glyphs, whose offsets are one more.
    let starts: Vec<u32> = (0..=loca.len()).filter_map(|index| loca.get_raw(index)).collect();
    let mut boundaries = starts.clone();
    boundaries.sort_unstable();
    boundaries.dedup();
    let end_of_glyf = u32::try_from(glyf.len()).ok()?;
    let mut outlines = Vec::new();
    let mut offsets = vec![0_u32];
    for pair in starts.windows(2) {
        let (start, next) = (pair[0].min(end_of_glyf), pair[1].min(end_of_glyf));
        // An entry equal to the next marks an empty glyph; any other glyph
        // ends where the next glyph in the table starts.
        let end = if next == start {
            start
        } else {
            boundaries.iter().copied().find(|&boundary| boundary > start).unwrap_or(end_of_glyf)
        };
        outlines.extend_from_slice(glyf.get(usize::try_from(start).ok()?..usize::try_from(end).ok()?)?);
        if outlines.len() > glyf.len().saturating_mul(MAX_GLYF_GROWTH) {
            return None;
        }
        offsets.push(u32::try_from(outlines.len()).ok()?);
    }
    let loca: Vec<u8> = offsets.iter().flat_map(|offset| offset.to_be_bytes()).collect();
    let mut fixed = data.to_vec();
    for (tag, table) in [(b"glyf", outlines.as_slice()), (b"loca", loca.as_slice())] {
        fixed.resize(fixed.len().next_multiple_of(TABLE_ALIGNMENT), 0);
        let offset = u32::try_from(fixed.len()).ok()?;
        fixed.extend_from_slice(table);
        let record = table_record(font, *tag)?;
        fixed.get_mut(record + RECORD_OFFSET..record + RECORD_OFFSET + 4)?.copy_from_slice(&offset.to_be_bytes());
        let length = u32::try_from(table.len()).ok()?.to_be_bytes();
        fixed.get_mut(record + RECORD_LENGTH..record + RECORD_LENGTH + 4)?.copy_from_slice(&length);
    }
    set_long_loca(font, &mut fixed)?;
    Some(fixed)
}

/// Marks the `loca` offsets of `data`, the program `font` reads, long.
fn set_long_loca(font: &FontRef<'_>, data: &mut [u8]) -> Option<()> {
    let record = font.table_directory.table_records().iter().find(|record| record.tag() == Tag::new(b"head"))?;
    let at = usize::try_from(record.offset()).ok()? + LOCA_FORMAT_OFFSET;
    data.get_mut(at..at + 2)?.copy_from_slice(&LONG_LOCA.to_be_bytes());
    Some(())
}

/// Where the table directory's record of `tag` starts in the program.
fn table_record(font: &FontRef<'_>, tag: [u8; 4]) -> Option<usize> {
    let index = font.table_directory.table_records().iter().position(|record| record.tag() == Tag::new(&tag))?;
    Some(TABLE_DIRECTORY_HEADER + index * TABLE_RECORD_SIZE)
}

// ========================================================================
// Tests
// ========================================================================

/// A Type 1 program whose `glyphs`, and `.notdef`, are squares 400 wide in
/// an advance of 500. Its encoding is the standard one, or, if `encoding`
/// is not empty, one of its own that those lines fill.
#[cfg(test)]
pub(crate) fn type1_program(encoding: &str, glyphs: &[&str]) -> Vec<u8> {
    const EEXEC_KEY: u16 = 55665;
    const CHARSTRING_KEY: u16 = 4330;
    const CIPHER_C1: u16 = 52845;
    const CIPHER_C2: u16 = 22719;
    // 0 500 hsbw, 0 0 rmoveto, 400 0 rlineto, 0 400 rlineto, -400 0
    // rlineto, closepath, endchar.
    const SQUARE: &[u8] = &[139, 248, 136, 13, 139, 139, 21, 248, 36, 139, 5, 139, 248, 36, 5, 252, 36, 139, 5, 9, 14];
    // `plain` under the Type 1 cipher, after four zero bytes.
    let encrypt = |plain: &[u8], mut key: u16| -> Vec<u8> {
        let encrypt_byte = |&byte: &u8| {
            let [high, _] = key.to_be_bytes();
            let cipher = byte ^ high;
            key = u16::from(cipher).wrapping_add(key).wrapping_mul(CIPHER_C1).wrapping_add(CIPHER_C2);
            cipher
        };
        [0; 4].iter().chain(plain).map(encrypt_byte).collect()
    };
    let encoding = if encoding.is_empty() {
        String::from("/Encoding StandardEncoding def")
    } else {
        format!("/Encoding 256 array\n0 1 255 {{1 index exch /.notdef put}} for\n{encoding}readonly def")
    };
    let clear = format!(
        "%!PS-AdobeFont-1.0: Test\n/FontName /Test def\n/FontType 1 def\n\
        /FontMatrix [0.001 0 0 0.001 0 0] readonly def\n{encoding}\n\
        /FontBBox {{0 0 400 400}} readonly def\ncurrentdict end\ncurrentfile eexec\n"
    );
    let square = encrypt(SQUARE, CHARSTRING_KEY);
    let mut private = b"dup /Private 8 dict dup begin\n/lenIV 4 def\n".to_vec();
    private.extend_from_slice(format!("2 index /CharStrings {} dict dup begin\n", glyphs.len() + 1).as_bytes());
    for name in [".notdef"].iter().chain(glyphs) {
        private.extend_from_slice(format!("/{name} {} RD ", square.len()).as_bytes());
        private.extend_from_slice(&square);
        private.extend_from_slice(b" ND\n");
    }
    private.extend_from_slice(b"end\nend\nmark currentfile closefile\n");
    [clear.as_bytes(), &encrypt(&private, EEXEC_KEY)].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Outline tables as a TrueType program has them, empty.
    const TRUETYPE: [(&[u8; 4], &[u8]); 2] = [(b"glyf", &[0; 4]), (b"loca", &[0; 4])];

    /// An sfnt holding a `head` table with `units` per em, and `extra`
    /// tables.
    /// An sfnt of `extra` tables, with a `head` of `units` per em if any.
    fn sfnt_data(units: Option<u16>, extra: &[(&[u8; 4], &[u8])]) -> Bytes {
        sfnt_data_with_loca(units, 0, extra)
    }

    /// As [`sfnt_data`], with `loca_format` as the `head`'s
    /// `indexToLocFormat`.
    fn sfnt_data_with_loca(units: Option<u16>, loca_format: i16, extra: &[(&[u8; 4], &[u8])]) -> Bytes {
        const DIRECTORY: usize = 12;
        const RECORD: usize = 16;
        const HEAD_LENGTH: usize = 54;
        const MAGIC_OFFSET: usize = 12;
        const UNITS_OFFSET: usize = 18;
        let mut head = vec![0_u8; HEAD_LENGTH];
        head[..4].copy_from_slice(&[0, 1, 0, 0]);
        head[MAGIC_OFFSET..MAGIC_OFFSET + 4].copy_from_slice(&0x5F0F_3CF5_u32.to_be_bytes());
        head[UNITS_OFFSET..UNITS_OFFSET + 2].copy_from_slice(&units.unwrap_or_default().to_be_bytes());
        head[LOCA_FORMAT_OFFSET..LOCA_FORMAT_OFFSET + 2].copy_from_slice(&loca_format.to_be_bytes());
        // Records sorted by tag, as readers search them.
        let mut tables: Vec<(&[u8; 4], &[u8])> = extra.to_vec();
        if units.is_some() {
            tables.push((b"head", &head));
        }
        tables.sort_by_key(|(tag, _)| **tag);
        let count = u16::try_from(tables.len()).unwrap();
        let mut data = vec![0, 1, 0, 0];
        data.extend_from_slice(&count.to_be_bytes());
        data.resize(DIRECTORY, 0);
        let mut offset = DIRECTORY + RECORD * tables.len();
        for (tag, table) in &tables {
            data.extend_from_slice(*tag);
            data.extend_from_slice(&[0; 4]);
            data.extend_from_slice(&u32::try_from(offset).unwrap().to_be_bytes());
            data.extend_from_slice(&u32::try_from(table.len()).unwrap().to_be_bytes());
            offset += table.len();
        }
        for (_, table) in &tables {
            data.extend_from_slice(table);
        }
        Bytes::from(data)
    }

    #[test]
    fn test_glyphs_out_of_order_in_loca_are_read() {
        // Three glyphs: 0 empty, 1 at bytes 12..24 and 2 at 0..12, listed
        // in that order, so glyph 1's entry lies past glyph 2's.
        let mut glyf = vec![0_u8; 24];
        glyf[..2].copy_from_slice(&1_i16.to_be_bytes());
        glyf[12..14].copy_from_slice(&2_i16.to_be_bytes());
        let loca: Vec<u8> = [12_u32, 12, 0, 24].iter().flat_map(|offset| offset.to_be_bytes()).collect();
        let data = sfnt_data_with_loca(Some(1000), 1, &[(b"glyf", &glyf), (b"loca", &loca)]);
        let Program::Sfnt(data) = Program::sfnt(&data).unwrap() else { panic!("not an sfnt") };
        let font = FontRef::new(&data).unwrap();
        let (loca, glyf) = (font.loca(Some(true)).unwrap(), font.table_data(Tag::new(b"glyf")).unwrap());
        // Each glyph's range, and the contour count it starts with.
        let glyph = |index: usize| {
            let (start, end) = (loca.get_raw(index).unwrap() as usize, loca.get_raw(index + 1).unwrap() as usize);
            (end - start, glyf.as_bytes().get(start..start + 2).map(|count| i16::from_be_bytes([count[0], count[1]])))
        };
        assert_eq!(glyph(0).0, 0);
        assert_eq!([glyph(1), glyph(2)], [(12, Some(2)), (12, Some(1))]);
    }

    #[test]
    fn test_damaged_loca_format_reads_as_long() {
        // A long `loca` of one glyph eight bytes into `glyf`.
        let loca: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 8];
        let tables: [(&[u8; 4], &[u8]); 2] = [(b"glyf", &[0; 8]), (b"loca", loca)];
        let program = Program::sfnt(&sfnt_data_with_loca(Some(1000), 256, &tables)).unwrap();
        let Program::Sfnt(data) = program else { panic!("not an sfnt") };
        assert_eq!(FontRef::new(&data).unwrap().head().unwrap().index_to_loc_format(), LONG_LOCA);
        // A valid format is kept as it is.
        let Program::Sfnt(data) = Program::sfnt(&sfnt_data(Some(1000), &TRUETYPE)).unwrap() else { panic!() };
        assert_eq!(FontRef::new(&data).unwrap().head().unwrap().index_to_loc_format(), 0);
    }

    #[test]
    fn test_type1_reads_an_opentype_program_through_its_cff() {
        let cff = include_bytes!("../../../../fonts/Sans.pfb");
        let program = Program::sfnt(&sfnt_data(Some(1000), &[(b"CFF ", cff)])).unwrap();
        assert!(matches!(program.for_type1(), Program::Cff(_)));
        // Without CFF data, the sfnt stays.
        let program = Program::sfnt(&sfnt_data(Some(1000), &TRUETYPE)).unwrap();
        assert!(matches!(program.for_type1(), Program::Sfnt(_)));
    }

    #[test]
    fn test_opentype_program_without_head_reads_through_its_cff() {
        let cff = include_bytes!("../../../../fonts/Sans.pfb");
        let headless = sfnt_data(None, &[(b"CFF ", cff)]);
        assert!(Program::sfnt(&headless).is_none());
        assert!(matches!(Program::headless_cff(&headless), Some(Program::Cff(_))));
        // With a `head`, the sfnt reads as it is.
        assert!(Program::headless_cff(&sfnt_data(Some(1000), &[(b"CFF ", cff)])).is_none());
    }

    #[test]
    fn test_sfnt_with_damaged_units_per_em_is_refused() {
        assert!(Program::sfnt(&sfnt_data(Some(1000), &TRUETYPE)).is_some());
        assert!(Program::sfnt(&sfnt_data(Some(14), &TRUETYPE)).is_none());
    }

    #[test]
    fn test_sfnt_cut_short_of_its_outlines_is_refused() {
        let whole = sfnt_data(Some(1000), &TRUETYPE);
        assert!(Program::sfnt(&whole).is_some());
        // `glyf` comes before `head` and `loca` after; cut into `loca`.
        assert!(Program::sfnt(&whole.slice(..whole.len() - 1)).is_none());
        // No outline tables at all.
        assert!(Program::sfnt(&sfnt_data(Some(1000), &[])).is_none());
    }

    /// `skrifa` reads Type 1 programs only with its `type1` feature on;
    /// without it every one is refused, and a substitute drawn instead.
    #[test]
    fn test_type1_program_gives_its_own_outline_and_advance() {
        let program = Program::type1(&Bytes::from(type1_program("", &["A"]))).expect("the program is read");
        let glyph = program.glyph_by_name("A").expect("it has an A");
        assert!((program.advance(glyph).unwrap() - 0.5).abs() < 1e-6);
        assert!(program.outline(glyph).unwrap().elements().len() >= 4, "a square has four sides");
    }
}
