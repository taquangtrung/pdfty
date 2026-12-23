//! Fonts embedded in a document and cut down to the glyphs it uses.
//!
//! A font is written as a Type 0 font with the `Identity-H` encoding: each
//! glyph is shown by a two-byte code, the glyph's number in the subset. The
//! subset is a CID font: `CIDFontType2` over a TrueType program, or
//! `CIDFontType0` over a bare CFF program, with the widths of the glyphs
//! used and a ToUnicode CMap so the text can be extracted again.
//!
//! [`FontEmbedder::shape`] runs text through the font's OpenType layout
//! first, for kerning, ligatures, marks and the scripts whose glyphs are not
//! one per character in order.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::ops::Range;
use std::sync::Arc;

use crate::internal::content::ops::{MarkedContentProperties, Op, TextPiece};
use crate::internal::core::model::encode_text;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString, Stream, StringFormat};
use bytes::Bytes;
use harfrust::{Buffer, ShapeOptions, ShaperFont};
use skrifa::charmap::Charmap;
use skrifa::instance::{LocationRef, Size};
use skrifa::raw::FontRef;
use skrifa::raw::types::Tag;
use skrifa::string::StringId;
use skrifa::{GlyphId, MetadataProvider};
use subsetter::GlyphRemapper;
use thiserror::Error;

// ========================================================================
// Constants
// ========================================================================

/// Units of glyph space to the em in a PDF font.
const GLYPH_SPACE_EM: f32 = 1000.0;
/// The glyph every font has, shown for a character the font lacks.
const NOTDEF: u16 = 0;
/// The most mappings one `beginbfchar` block of a CMap may hold.
const BFCHAR_BLOCK: usize = 100;
/// Letters in the tag that names a subset, as in `ABCDEF+Name`.
const SUBSET_TAG_LEN: usize = 6;
/// Letters a subset tag is made of.
const SUBSET_TAG_LETTERS: u64 = 26;
/// The name used when the font has no PostScript name.
const FALLBACK_NAME: &str = "Font";
/// The stem width written to the descriptor: no font table gives it, and
/// readers use it only to synthesize a substitute.
const STEM_V: i64 = 80;
/// Font descriptor flags.
const FLAG_FIXED_PITCH: i64 = 1 << 0;
const FLAG_SYMBOLIC: i64 = 1 << 2;
const FLAG_ITALIC: i64 = 1 << 6;
/// FNV-1a parameters, for a subset tag that is the same on every run.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

const CFF: Tag = Tag::new(b"CFF ");
const GLYF: Tag = Tag::new(b"glyf");

/// The ToUnicode CMap around its mappings.
const CMAP_HEADER: &str = "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n";
const CMAP_FOOTER: &str = "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n";

// ========================================================================
// Data Structures
// ========================================================================

/// A font being embedded: it records the glyphs that text shown with it
/// uses, then writes itself, cut down to them, into a document.
#[derive(Debug)]
pub struct FontEmbedder {
    data: Bytes,
    index: u32,
    metrics: FaceMetrics,
    outlines: Outlines,
    remapper: GlyphRemapper,
    shaping: ShapingFace,
    /// The glyphs used, by their number in the subset.
    used: BTreeMap<u16, UsedGlyph>,
}

/// Text shaped in a font: the operators that show it, and its width.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ShapedText {
    /// Operators that show the text from the current text position, for
    /// use between `BT` and `ET` once `Tf` selects the font at the size
    /// shaped for. `TJ` carries the font's kerning and mark placement as
    /// adjustments, `Ts` raises or lowers the glyphs the font moves up or
    /// down, and an `/ActualText` span holds the text when its glyphs alone
    /// would not extract as it. They assume no character or word spacing,
    /// horizontal scaling of 100 and no rise, and leave the rise at 0.
    pub ops: Vec<Op>,
    /// How far the text advances, in text space at the size shaped for.
    pub width: f64,
}

/// Why a font cannot be embedded.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum FontError {
    /// The data is not a TrueType or OpenType font, or has no face at the
    /// index given.
    #[error("the data is not a TrueType or OpenType font")]
    NotAFont,
    /// The font could not be cut down to the glyphs used.
    #[error("the font could not be cut down to the glyphs used")]
    Subset,
    /// The font's outlines are CFF2, or it has none.
    #[error("the font has no TrueType or CFF outlines")]
    UnsupportedOutlines,
}

/// What the font descriptor says of the face, in glyph space.
#[derive(Clone, Debug)]
struct FaceMetrics {
    ascent: f64,
    bbox: [f64; 4],
    cap_height: f64,
    descent: f64,
    is_fixed_pitch: bool,
    italic_angle: f64,
    postscript_name: String,
    units_per_em: f32,
}

/// The kind of glyph program a font holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outlines {
    Cff,
    TrueType,
}

/// A glyph of the subset.
#[derive(Clone, Debug)]
struct UsedGlyph {
    /// The text it shows, for the ToUnicode CMap; `None` for `.notdef` and
    /// glyphs that stand for no text of their own.
    text: Option<String>,
    /// Its advance in glyph space.
    width: i64,
}

/// A glyph placed by shaping, in font units.
#[derive(Clone, Debug)]
struct PlacedGlyph {
    advance: i32,
    glyph: GlyphId,
    /// The cluster of the text the glyph is part of: the characters that
    /// shaping turned into a group of glyphs together.
    cluster: Range<usize>,
    x_offset: i32,
    y_offset: i32,
}

/// The face as harfrust reads it, kept so its layout tables are parsed
/// once.
#[derive(Clone)]
struct ShapingFace(harfrust::Font);

/// The operators that show shaped glyphs, built a glyph at a time.
#[derive(Debug, Default)]
struct TextRun {
    /// Codes of the glyphs not yet put in `pieces`.
    codes: Vec<u8>,
    ops: Vec<Op>,
    /// How far right of where the last glyph left it the next one goes, in
    /// glyph space.
    pending: i64,
    /// The `TJ` array being built.
    pieces: Vec<TextPiece>,
    /// The current rise, in font units.
    rise: i32,
    /// Text space units to the font unit.
    rise_scale: f32,
}

// ========================================================================
// FontEmbedder
// ========================================================================

impl FontEmbedder {
    /// A font to embed, from the face at `index` of `data` (0 unless the
    /// data is a collection).
    pub fn new(data: impl Into<Bytes>, index: u32) -> Result<Self, FontError> {
        let data = data.into();
        let font = FontRef::from_index(&data, index).map_err(|_| FontError::NotAFont)?;
        let outlines = if font.table_data(GLYF).is_some() {
            Outlines::TrueType
        } else if font.table_data(CFF).is_some() {
            Outlines::Cff
        } else {
            return Err(FontError::UnsupportedOutlines);
        };
        let metrics = FaceMetrics::read(&font);
        let source: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(data.clone());
        let shaping = ShapingFace(harfrust::Font::new(source, index).ok_or(FontError::NotAFont)?);
        let mut embedder = Self {
            data: data.clone(),
            index,
            metrics,
            outlines,
            remapper: GlyphRemapper::new(),
            shaping,
            used: BTreeMap::new(),
        };
        let notdef_width = embedder.advance(&font, GlyphId::new(u32::from(NOTDEF)));
        embedder.used.insert(NOTDEF, UsedGlyph { text: None, width: notdef_width });
        Ok(embedder)
    }

    /// The codes that show `text` in this font, two bytes a character, and
    /// records its glyphs for the subset. A character the font lacks shows
    /// as `.notdef`.
    pub fn encode(&mut self, text: &str) -> Vec<u8> {
        let data = self.data.clone();
        let Ok(font) = FontRef::from_index(&data, self.index) else {
            // `new` read this face, so this is never reached.
            return text.chars().flat_map(|_| NOTDEF.to_be_bytes()).collect();
        };
        let charmap = font.charmap();
        let mut codes = Vec::with_capacity(text.len() * 2);
        for ch in text.chars() {
            let glyph = charmap.map(ch).and_then(|glyph| Some((glyph, u16::try_from(glyph.to_u32()).ok()?)));
            let code = match glyph {
                Some((glyph, old)) => {
                    let width = self.advance(&font, glyph);
                    let code = self.remapper.remap(old);
                    self.used.entry(code).or_insert(UsedGlyph { text: Some(ch.to_string()), width });
                    code
                }
                None => NOTDEF,
            };
            codes.extend(code.to_be_bytes());
        }
        codes
    }

    /// Shapes `text` with the font's OpenType layout and returns the
    /// operators that show it at `size`, recording its glyphs for the
    /// subset. The script and direction are guessed from the text; a
    /// right-to-left run comes out in the order it is drawn, left to right.
    pub fn shape(&mut self, text: &str, size: f32) -> ShapedText {
        let data = self.data.clone();
        let Ok(font) = FontRef::from_index(&data, self.index) else {
            // `new` read this face, so this is never reached.
            return ShapedText { ops: Vec::new(), width: 0.0 };
        };
        let glyphs = self.place(text);
        let texts = glyph_texts(text, &glyphs, &font.charmap());
        let mut run = TextRun { rise_scale: size / self.metrics.units_per_em, ..TextRun::default() };
        let mut extracted = String::with_capacity(text.len());
        let mut faithful = true;
        let mut total = 0;
        for (glyph, shown) in glyphs.iter().zip(texts) {
            let width = self.advance(&font, glyph.glyph);
            let code = match u16::try_from(glyph.glyph.to_u32()) {
                Ok(old) if glyph.glyph.to_u32() != u32::from(NOTDEF) => self.remapper.remap(old),
                Ok(_) | Err(_) => NOTDEF,
            };
            if code != NOTDEF {
                let used = self.used.entry(code).or_insert(UsedGlyph { text: None, width });
                if used.text.is_none() {
                    used.text.clone_from(&shown);
                }
                faithful &= used.text == shown;
                extracted.push_str(used.text.as_deref().unwrap_or_default());
            }
            let advance = to_glyph_space(glyph_units(glyph.advance), self.metrics.units_per_em);
            let x_offset = to_glyph_space(glyph_units(glyph.x_offset), self.metrics.units_per_em);
            run.show(code, x_offset, advance - x_offset - width, glyph.y_offset);
            total += advance;
        }
        faithful &= extracted == text;
        let mut ops = run.finish();
        if !faithful && !ops.is_empty() {
            let properties = Dictionary::from_iter([(Name::from(b"ActualText"), Object::String(encode_text(text)))]);
            ops.insert(
                0,
                Op::BeginMarkedContentWithProperties(MarkedContentProperties {
                    properties: Object::Dictionary(properties),
                    tag: Name::from(b"Span"),
                }),
            );
            ops.push(Op::EndMarkedContent);
        }
        #[expect(clippy::cast_precision_loss, reason = "a width in glyph space is far below 2^52")]
        let width = total as f64 * f64::from(size) / f64::from(GLYPH_SPACE_EM);
        ShapedText { ops, width }
    }

    /// The advance of `text` shaped in this font, in ems: multiplied by the
    /// font size, it is the width in text space.
    #[must_use]
    pub fn text_width(&self, text: &str) -> f64 {
        let total: i64 = self
            .place(text)
            .iter()
            .map(|glyph| to_glyph_space(glyph_units(glyph.advance), self.metrics.units_per_em))
            .sum();
        #[expect(clippy::cast_precision_loss, reason = "a width in glyph space is far below 2^52")]
        let total = total as f64;
        total / f64::from(GLYPH_SPACE_EM)
    }

    /// The glyphs that show `text`, placed by the font's layout tables.
    fn place(&self, text: &str) -> Vec<PlacedGlyph> {
        let shaper = ShaperFont::new(&self.shaping.0);
        let mut buffer = Buffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        if harfrust::shape(&shaper, &mut buffer, ShapeOptions::new()).is_err() {
            return Vec::new();
        }
        let infos = buffer.glyph_infos();
        let mut starts: Vec<usize> = infos.iter().filter_map(|info| usize::try_from(info.cluster).ok()).collect();
        starts.sort_unstable();
        starts.dedup();
        infos
            .iter()
            .zip(buffer.glyph_positions())
            .map(|(info, position)| {
                let start = usize::try_from(info.cluster).unwrap_or(text.len());
                let end = starts.get(starts.partition_point(|&other| other <= start)).copied().unwrap_or(text.len());
                PlacedGlyph {
                    advance: position.x_advance,
                    glyph: GlyphId::new(info.glyph_id),
                    cluster: start..end,
                    x_offset: position.x_offset,
                    y_offset: position.y_offset,
                }
            })
            .collect()
    }

    /// Writes the font, cut down to the glyphs encoded so far, into `store`
    /// and returns the Type 0 font dictionary to name in a page's resources.
    pub fn embed(self, store: &mut Store) -> Result<ObjectId, FontError> {
        let subset = subsetter::subset(&self.data, self.index, &self.remapper).map_err(|_| FontError::Subset)?;
        let base_font = format!("{}+{}", subset_tag(&self.used), self.metrics.postscript_name).into_bytes();
        let (file_key, program, subtype): (&[u8], Stream, &[u8]) = match self.outlines {
            Outlines::TrueType => {
                let length = i64::try_from(subset.len()).unwrap_or(i64::MAX);
                let dict = Dictionary::from_iter([(Name::from(b"Length1"), Object::Integer(length))]);
                (b"FontFile2", Stream::new(dict, subset), b"CIDFontType2")
            }
            Outlines::Cff => {
                let font = FontRef::new(&subset).map_err(|_| FontError::Subset)?;
                let cff = font.table_data(CFF).ok_or(FontError::Subset)?;
                let dict = Dictionary::from_iter([(Name::from(b"Subtype"), name(b"CIDFontType0C"))]);
                (b"FontFile3", Stream::new(dict, cff.as_bytes().to_vec()), b"CIDFontType0")
            }
        };
        let program = store.insert(Object::Stream(program));
        let mut descriptor = self.metrics.descriptor(&base_font);
        descriptor.insert(file_key, Object::Reference(program));
        let descriptor = store.insert(Object::Dictionary(descriptor));

        let system_info = Dictionary::from_iter([
            (Name::from(b"Registry"), Object::String(PdfString::literal(&b"Adobe"[..]))),
            (Name::from(b"Ordering"), Object::String(PdfString::literal(&b"Identity"[..]))),
            (Name::from(b"Supplement"), Object::Integer(0)),
        ]);
        let mut cid_font = Dictionary::from_iter([
            (Name::from(b"Type"), name(b"Font")),
            (Name::from(b"Subtype"), name(subtype)),
            (Name::from(b"BaseFont"), name(&base_font)),
            (Name::from(b"CIDSystemInfo"), Object::Dictionary(system_info)),
            (Name::from(b"FontDescriptor"), Object::Reference(descriptor)),
            (Name::from(b"W"), Object::Array(self.widths())),
        ]);
        if self.outlines == Outlines::TrueType {
            cid_font.insert(b"CIDToGIDMap", name(b"Identity"));
        }
        let cid_font = store.insert(Object::Dictionary(cid_font));
        let to_unicode = store.insert(Object::Stream(Stream::new(Dictionary::new(), self.to_unicode())));

        Ok(store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Type"), name(b"Font")),
            (Name::from(b"Subtype"), name(b"Type0")),
            (Name::from(b"BaseFont"), name(&base_font)),
            (Name::from(b"Encoding"), name(b"Identity-H")),
            (Name::from(b"DescendantFonts"), Object::Array(vec![Object::Reference(cid_font)])),
            (Name::from(b"ToUnicode"), Object::Reference(to_unicode)),
        ]))))
    }

    /// The advance of `glyph` in glyph space.
    fn advance(&self, font: &FontRef<'_>, glyph: GlyphId) -> i64 {
        let advance = font.glyph_metrics(Size::unscaled(), LocationRef::default()).advance_width(glyph).unwrap_or(0.0);
        to_glyph_space(advance, self.metrics.units_per_em)
    }

    /// The `/W` array: each run of consecutive codes as its first code and
    /// the array of their widths.
    fn widths(&self) -> Vec<Object> {
        let mut runs: Vec<(u16, Vec<Object>)> = Vec::new();
        for (&code, glyph) in &self.used {
            match runs.last_mut() {
                Some((first, widths)) if usize::from(*first) + widths.len() == usize::from(code) => {
                    widths.push(Object::Integer(glyph.width));
                }
                Some(_) | None => runs.push((code, vec![Object::Integer(glyph.width)])),
            }
        }
        runs.into_iter()
            .flat_map(|(first, widths)| [Object::Integer(i64::from(first)), Object::Array(widths)])
            .collect()
    }

    /// The ToUnicode CMap: each code to the character it was encoded from.
    fn to_unicode(&self) -> Vec<u8> {
        let mappings: Vec<(u16, &str)> =
            self.used.iter().filter_map(|(&code, glyph)| Some((code, glyph.text.as_deref()?))).collect();
        let mut cmap = String::from(CMAP_HEADER);
        for block in mappings.chunks(BFCHAR_BLOCK) {
            let _ = writeln!(cmap, "{} beginbfchar", block.len());
            for &(code, text) in block {
                let _ = write!(cmap, "<{code:04X}> <");
                for unit in text.encode_utf16() {
                    let _ = write!(cmap, "{unit:04X}");
                }
                cmap.push_str(">\n");
            }
            cmap.push_str("endbfchar\n");
        }
        cmap.push_str(CMAP_FOOTER);
        cmap.into_bytes()
    }
}

// ========================================================================
// ShapingFace
// ========================================================================

impl fmt::Debug for ShapingFace {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("ShapingFace").finish_non_exhaustive()
    }
}

// ========================================================================
// TextRun
// ========================================================================

impl TextRun {
    /// Shows the glyph `code` moved `x_offset` right and `rise` font units
    /// up, then moves on `after` beyond its width; offsets in glyph space.
    fn show(&mut self, code: u16, x_offset: i64, after: i64, rise: i32) {
        if rise != self.rise {
            self.end_array();
            self.ops.push(Op::SetTextRise(glyph_units(rise) * self.rise_scale));
            self.rise = rise;
        }
        self.pending += x_offset;
        self.move_pending();
        self.codes.extend(code.to_be_bytes());
        self.pending += after;
    }

    /// The operators, the last adjustment kept so the text position ends
    /// where the text's advance does, and the rise put back to 0.
    fn finish(mut self) -> Vec<Op> {
        self.move_pending();
        self.end_array();
        if self.rise != 0 {
            self.ops.push(Op::SetTextRise(0.0));
        }
        self.ops
    }

    /// Adds the pending move to the array as an adjustment.
    fn move_pending(&mut self) {
        if self.pending == 0 {
            return;
        }
        self.end_codes();
        #[expect(clippy::cast_precision_loss, reason = "an adjustment in glyph space is far below 2^23")]
        let adjustment = -(self.pending as f32);
        self.pieces.push(TextPiece::Adjustment(adjustment));
        self.pending = 0;
    }

    fn end_codes(&mut self) {
        if !self.codes.is_empty() {
            let bytes = Bytes::from(std::mem::take(&mut self.codes));
            self.pieces.push(TextPiece::Text(PdfString { bytes, format: StringFormat::Hexadecimal }));
        }
    }

    fn end_array(&mut self) {
        self.end_codes();
        if !self.pieces.is_empty() {
            self.ops.push(Op::ShowTextAdjusted(std::mem::take(&mut self.pieces)));
        }
    }
}

// ========================================================================
// FaceMetrics
// ========================================================================

impl FaceMetrics {
    fn read(font: &FontRef<'_>) -> Self {
        let metrics = font.metrics(Size::unscaled(), LocationRef::default());
        let units_per_em = f32::from(metrics.units_per_em.max(1));
        let scale = |value: f32| f64::from(value * GLYPH_SPACE_EM / units_per_em);
        let (ascent, descent) = (scale(metrics.ascent), scale(metrics.descent));
        let bbox = metrics.bounds.map_or([0.0, descent, f64::from(GLYPH_SPACE_EM), ascent], |bounds| {
            [scale(bounds.x_min), scale(bounds.y_min), scale(bounds.x_max), scale(bounds.y_max)]
        });
        let postscript_name = font
            .localized_strings(StringId::POSTSCRIPT_NAME)
            .english_or_first()
            .map(|name| name.chars().filter(char::is_ascii_graphic).filter(|ch| !is_delimiter(*ch)).collect())
            .filter(|name: &String| !name.is_empty())
            .unwrap_or_else(|| FALLBACK_NAME.to_owned());
        Self {
            ascent,
            bbox,
            cap_height: metrics.cap_height.map_or(ascent, scale),
            descent,
            is_fixed_pitch: metrics.is_monospace,
            italic_angle: f64::from(metrics.italic_angle),
            postscript_name,
            units_per_em,
        }
    }

    /// The font descriptor, without its font file.
    fn descriptor(&self, font_name: &[u8]) -> Dictionary {
        let mut flags = FLAG_SYMBOLIC;
        if self.is_fixed_pitch {
            flags |= FLAG_FIXED_PITCH;
        }
        if self.italic_angle != 0.0 {
            flags |= FLAG_ITALIC;
        }
        Dictionary::from_iter([
            (Name::from(b"Type"), name(b"FontDescriptor")),
            (Name::from(b"FontName"), name(font_name)),
            (Name::from(b"Flags"), Object::Integer(flags)),
            (Name::from(b"FontBBox"), Object::Array(self.bbox.map(Object::Real).to_vec())),
            (Name::from(b"ItalicAngle"), Object::Real(self.italic_angle)),
            (Name::from(b"Ascent"), Object::Real(self.ascent)),
            (Name::from(b"Descent"), Object::Real(self.descent)),
            (Name::from(b"CapHeight"), Object::Real(self.cap_height)),
            (Name::from(b"StemV"), Object::Integer(STEM_V)),
        ])
    }
}

// ========================================================================
// Helpers
// ========================================================================

fn name(bytes: &[u8]) -> Object {
    Object::Name(Name::from(bytes))
}

/// The text each glyph stands for, for the ToUnicode CMap. A glyph alone
/// in its cluster stands for all of it, as a ligature does. In a cluster of
/// several glyphs, a glyph the font maps a character of the cluster to
/// stands for that character; the characters left go one each to the
/// glyphs left, in order, or all to the first of them when the counts
/// differ.
fn glyph_texts(text: &str, glyphs: &[PlacedGlyph], charmap: &Charmap<'_>) -> Vec<Option<String>> {
    let mut texts = vec![None; glyphs.len()];
    let mut clusters: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (index, glyph) in glyphs.iter().enumerate() {
        clusters.entry(glyph.cluster.start).or_default().push(index);
    }
    for members in clusters.values() {
        let cluster = &text[glyphs[members[0]].cluster.clone()];
        if let [only] = members[..] {
            texts[only] = Some(cluster.to_owned());
            continue;
        }
        let mut left: Vec<char> = Vec::new();
        for ch in cluster.chars() {
            let nominal = charmap.map(ch);
            match members.iter().find(|&&index| texts[index].is_none() && Some(glyphs[index].glyph) == nominal) {
                Some(&index) => texts[index] = Some(ch.to_string()),
                None => left.push(ch),
            }
        }
        let unmatched: Vec<usize> = members.iter().copied().filter(|&index| texts[index].is_none()).collect();
        if unmatched.len() == left.len() {
            for (index, ch) in unmatched.into_iter().zip(left) {
                texts[index] = Some(ch.to_string());
            }
        } else if let Some(&first) = unmatched.first().filter(|_| !left.is_empty()) {
            texts[first] = Some(left.into_iter().collect());
        }
    }
    texts
}

/// A position harfrust gives, in font units, as a float.
fn glyph_units(value: i32) -> f32 {
    #[expect(clippy::cast_precision_loss, reason = "positions in font units are far below 2^23")]
    let value = value as f32;
    value
}

/// `value` in font units as a whole number of glyph space units.
fn to_glyph_space(value: f32, units_per_em: f32) -> i64 {
    #[expect(clippy::cast_possible_truncation, reason = "font units fit in i64 many times over")]
    let units = (value * GLYPH_SPACE_EM / units_per_em).round() as i64;
    units
}

/// Whether `ch` ends a name in PDF syntax.
fn is_delimiter(ch: char) -> bool {
    matches!(ch, '(' | ')' | '<' | '>' | '[' | ']' | '{' | '}' | '/' | '%' | '#')
}

/// Six capital letters that name the subset, the same for the same glyphs.
fn subset_tag(used: &BTreeMap<u16, UsedGlyph>) -> String {
    let mut hash = used
        .keys()
        .flat_map(|code| code.to_be_bytes())
        .fold(FNV_OFFSET, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME));
    let mut tag = String::with_capacity(SUBSET_TAG_LEN);
    for _ in 0..SUBSET_TAG_LEN {
        let letter = u8::try_from(hash % SUBSET_TAG_LETTERS).unwrap_or(0);
        tag.push(char::from(b'A' + letter));
        hash /= SUBSET_TAG_LETTERS;
    }
    tag
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    #[cfg(feature = "content")]
    use crate::internal::content::text::extract_page_text;
    use crate::internal::core::filter::{decode, filter_steps};
    use crate::internal::core::limits::Limits;
    use crate::internal::core::model::page;
    use crate::internal::core::store::OpenOptions;
    use crate::internal::core::write::{SaveMode, SaveOptions, save};
    use bytes::Bytes;
    use skrifa::raw::TableProvider;

    use super::*;

    const ASCII_TTF: &[u8] = include_bytes!("../../../tests/fonts/NotoSansAscii.ttf");
    const CJK_OTF: &[u8] = include_bytes!("../../../tests/fonts/NotoSansCjkFew.otf");
    const KERN_LIGA_TTF: &[u8] = include_bytes!("../../../tests/fonts/NotoSansKernLiga.ttf");
    const DEVANAGARI_TTF: &[u8] = include_bytes!("../../../tests/fonts/NotoSansDevanagariFew.ttf");

    /// The codes and adjustments of shaped text, in order, codes as the
    /// text the ToUnicode CMap gives them.
    fn shown(embedder: &FontEmbedder, shaped: &ShapedText) -> Vec<String> {
        let mut shown = Vec::new();
        for op in &shaped.ops {
            let Op::ShowTextAdjusted(pieces) = op else { continue };
            for piece in pieces {
                match piece {
                    TextPiece::Adjustment(adjustment) => shown.push(format!("{adjustment}")),
                    TextPiece::Text(codes) => shown.extend(codes.bytes.chunks(2).map(|code| {
                        let code = u16::from_be_bytes([code[0], code[1]]);
                        embedder.used[&code].text.clone().unwrap_or_default()
                    })),
                }
            }
        }
        shown
    }

    /// A one-page document showing `text` in `font`, saved and opened again.
    fn round_trip(font: &[u8], text: &str) -> Store {
        let mut store = Store::new(Limits::default());
        let mut embedder = FontEmbedder::new(font.to_vec(), 0).unwrap();
        let hex = embedder.encode(text).iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02X}");
            hex
        });
        let font = embedder.embed(&mut store).unwrap();
        let content = store
            .insert(Object::Stream(Stream::new(Dictionary::new(), format!("BT /F1 12 Tf 50 700 Td <{hex}> Tj ET"))));
        let resources = Dictionary::from_iter([(
            Name::from(b"Font"),
            Object::Dictionary(Dictionary::from_iter([(Name::from(b"F1"), Object::Reference(font))])),
        )]);
        let catalog = store.catalog().unwrap();
        let pages = catalog.as_dict().unwrap().get(b"Pages").and_then(Object::as_reference).unwrap();
        let page = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Type"), name(b"Page")),
            (Name::from(b"Parent"), Object::Reference(pages)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 612, 792].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
            (Name::from(b"Contents"), Object::Reference(content)),
        ])));
        let mut tree = store.get(pages).unwrap().as_dict().unwrap().clone();
        tree.insert(b"Kids", Object::Array(vec![Object::Reference(page)]));
        tree.insert(b"Count", Object::Integer(1));
        store.update(pages, Object::Dictionary(tree));
        let saved = save(&store, SaveMode::FullRewrite, &SaveOptions::default()).unwrap();
        Store::open(Bytes::from(saved), OpenOptions::default()).unwrap()
    }

    #[cfg(feature = "content")]
    fn page_text(store: &Store) -> String {
        let page = page(store, 0).unwrap().unwrap();
        extract_page_text(store, &page).unwrap().plain_text()
    }

    fn decoded(stream: &Stream) -> Bytes {
        let steps = filter_steps(&stream.dict).unwrap();
        decode(stream.data.clone(), &steps, &Limits::default()).unwrap().data
    }

    fn descendant(store: &Store) -> Dictionary {
        let page = page(store, 0).unwrap().unwrap();
        let resources = store.get_key(&page.dict, b"Resources").unwrap().unwrap();
        let fonts = store.get_key(resources.as_dict().unwrap(), b"Font").unwrap().unwrap();
        let font = store.get_key(fonts.as_dict().unwrap(), b"F1").unwrap().unwrap();
        let descendants = store.get_key(font.as_dict().unwrap(), b"DescendantFonts").unwrap().unwrap();
        let first = descendants.as_array().unwrap()[0].as_reference().unwrap();
        store.get(first).unwrap().as_dict().unwrap().clone()
    }

    #[test]
    fn test_embedded_truetype_text_extracts_again_with_a_composite_glyph() {
        let store = round_trip(ASCII_TTF, "Héllo world");
        #[cfg(feature = "content")]
        assert_eq!(page_text(&store), "Héllo world");
        let cid_font = descendant(&store);
        assert_eq!(cid_font.get(b"Subtype").unwrap().as_name().unwrap(), b"CIDFontType2");
    }

    #[test]
    fn test_subset_holds_only_the_glyphs_used() {
        let store = round_trip(ASCII_TTF, "Hi");
        let cid_font = descendant(&store);
        let descriptor = store.get_key(&cid_font, b"FontDescriptor").unwrap().unwrap();
        let file = store.get_key(descriptor.as_dict().unwrap(), b"FontFile2").unwrap().unwrap();
        let program = decoded(file.as_stream().unwrap());
        let subset = FontRef::new(&program).unwrap();
        // .notdef, H and i.
        assert_eq!(subset.maxp().unwrap().num_glyphs(), 3);
    }

    #[test]
    fn test_widths_are_the_font_advances_by_code() {
        let mut embedder = FontEmbedder::new(ASCII_TTF.to_vec(), 0).unwrap();
        let codes = embedder.encode("lW");
        let font = FontRef::new(ASCII_TTF).unwrap();
        let advances = font.glyph_metrics(Size::unscaled(), LocationRef::default());
        let expected =
            |ch: char| to_glyph_space(advances.advance_width(font.charmap().map(ch).unwrap()).unwrap(), 1000.0);
        let code = |index: usize| i64::from(u16::from_be_bytes([codes[index * 2], codes[index * 2 + 1]]));
        // .notdef, l and W are codes 0, 1 and 2: one run.
        let widths = embedder.widths();
        assert_eq!(widths[0], Object::Integer(0));
        let run = widths[1].as_array().unwrap();
        assert_eq!(run[usize::try_from(code(0)).unwrap()], Object::Integer(expected('l')));
        assert_eq!(run[usize::try_from(code(1)).unwrap()], Object::Integer(expected('W')));
        assert_ne!(expected('l'), expected('W'));
    }

    #[test]
    fn test_embedded_cff_font_is_a_bare_cff_program() {
        let store = round_trip(CJK_OTF, "日本語");
        #[cfg(feature = "content")]
        assert_eq!(page_text(&store), "日本語");
        let cid_font = descendant(&store);
        assert_eq!(cid_font.get(b"Subtype").unwrap().as_name().unwrap(), b"CIDFontType0");
        assert!(cid_font.get(b"CIDToGIDMap").is_none());
        let descriptor = store.get_key(&cid_font, b"FontDescriptor").unwrap().unwrap();
        let file = store.get_key(descriptor.as_dict().unwrap(), b"FontFile3").unwrap().unwrap();
        let program = decoded(file.as_stream().unwrap());
        // A CFF header: major version 1, not an OpenType wrapper.
        assert_eq!(program[0], 1);
    }

    #[test]
    fn test_missing_character_shows_notdef_and_maps_to_no_text() {
        let mut embedder = FontEmbedder::new(ASCII_TTF.to_vec(), 0).unwrap();
        assert_eq!(embedder.encode("日"), vec![0, 0]);
        let cmap = String::from_utf8(embedder.to_unicode()).unwrap();
        assert!(!cmap.contains("beginbfchar"));
    }

    #[test]
    fn test_shaping_kerns_and_forms_ligatures_that_extract_as_their_letters() {
        let mut embedder = FontEmbedder::new(KERN_LIGA_TTF.to_vec(), 0).unwrap();
        let shaped = embedder.shape("AVfi", 10.0);
        let shown = shown(&embedder, &shaped);
        // A and V kern closer, which `TJ` writes as a positive adjustment,
        // and f and i are one glyph.
        assert_eq!(shown.len(), 4, "{shown:?}");
        assert_eq!([&shown[0], &shown[2], &shown[3]], ["A", "V", "fi"]);
        assert!(shown[1].parse::<f32>().unwrap() > 0.0, "{shown:?}");
        assert!(!shaped.ops.iter().any(|op| matches!(op, Op::BeginMarkedContentWithProperties(_))));
        assert!((shaped.width - embedder.text_width("AVfi") * 10.0).abs() < 1e-9);
        assert!(embedder.text_width("AV") < embedder.text_width("A") + embedder.text_width("V"));
    }

    #[test]
    fn test_shaping_reordered_script_keeps_the_text_in_an_actual_text_span() {
        let mut embedder = FontEmbedder::new(DEVANAGARI_TTF.to_vec(), 0).unwrap();
        // The vowel sign is drawn before its consonant.
        let shaped = embedder.shape("कि", 10.0);
        assert_eq!(shown(&embedder, &shaped), ["\u{93f}", "क"]);
        let Some(Op::BeginMarkedContentWithProperties(span)) = shaped.ops.first() else { panic!("{:?}", shaped.ops) };
        let actual = span.properties.as_dict().unwrap().get(b"ActualText").unwrap();
        assert_eq!(actual, &Object::String(encode_text("कि")));
        assert_eq!(shaped.ops.last(), Some(&Op::EndMarkedContent));
        // A conjunct is one glyph standing for all its characters.
        let shaped = embedder.shape("क्ष", 10.0);
        assert_eq!(shown(&embedder, &shaped), ["क्ष"]);
        assert!(!shaped.ops.iter().any(|op| matches!(op, Op::BeginMarkedContentWithProperties(_))));
    }

    #[test]
    fn test_data_that_is_not_a_font_is_refused() {
        assert_eq!(FontEmbedder::new(b"%PDF-1.7".to_vec(), 0).unwrap_err(), FontError::NotAFont);
    }
}
