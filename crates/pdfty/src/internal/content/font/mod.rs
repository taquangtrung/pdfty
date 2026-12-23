//! PDF fonts: from the codes a text operator shows to glyph outlines and
//! widths.
//!
//! Simple fonts (Type 1, CFF, TrueType), Type 0 fonts over CIDFonts, and
//! Type 3 fonts, whose glyphs the interpreter runs as content, are read. A font whose program is missing,
//! such as one of the standard 14 that is not embedded, still has its
//! widths, so text after it is placed right.

mod cmap;
pub(crate) mod data;
pub(crate) mod encoding;
mod mac_order;
#[rustfmt::skip]
mod metrics;
#[cfg(feature = "cjk-cmaps")]
mod predefined;
mod program;
pub(crate) mod standard;
mod tex_names;
mod type1_guard;

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::internal::core::error::Result;
use crate::internal::core::model::MissingFont;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object};
use bytes::Bytes;

pub use crate::internal::content::font::cmap::Code;

use crate::internal::content::font::cmap::{CMap, COLLECTION_LATIN_CHARS, FIRST_LATIN_CID, ToUnicode, is_unicode_cmap};
use crate::internal::content::font::encoding::{
    BaseEncoding, CODE_COUNT, FontEncoding, GlyphNames, text_for_name, unicode_for_name,
};
use crate::internal::content::font::mac_order::MAC_GLYPH_UNICODES;
#[cfg(feature = "cjk-cmaps")]
use crate::internal::content::font::predefined::{CollectionTexts, collection_texts};
use crate::internal::content::font::program::Program;
use crate::internal::content::font::standard::{
    FontRequest, NameSays, cjk_latin, is_standard_name, standard_font, substitute, substitute_widths, symbol_encoding,
};
use crate::internal::content::interp::Path;
use crate::internal::content::ops::{Point, Transform};
use crate::internal::content::stream::decode_counted;

// ========================================================================
// Constants
// ========================================================================

/// Glyph widths in `/Widths` are thousandths of the font size.
const WIDTH_SCALE: f32 = 0.001;

/// The glyph a font draws for a code it has no glyph for.
const NOTDEF_GLYPH: u32 = 0;

/// What a font with no descriptor is loaded as, when its name is not a
/// standard 14 name: the name's style words aside.
const UNDESCRIBED_FONT: &str = "Times-Roman";

/// The planes of Unicode.
const PLANE_COUNT: usize = 17;
/// How many bytes a UTF-16 unit takes in a code.
const UTF16_UNIT_LEN: u8 = 2;

/// The predefined CMaps whose codes are their CIDs start so.
const IDENTITY_PREFIX: &[u8] = b"Identity-";
/// The most CIDs whose widths say how a substitute's glyphs stretch.
const MAX_STRETCH_CIDS: usize = 1 << 17;
/// How many bytes a code of an Identity CMap takes.
const IDENTITY_CODE_LEN: u8 = 2;
/// The `/Ordering`s of the CJK character collections.
const CJK_ORDERINGS: [&[u8]; 5] = [b"CNS1", b"GB1", b"Japan1", b"Japan2", b"Korea1"];

/// A Type 3 font's `/FontMatrix` when it has none.
const DEFAULT_TYPE3_MATRIX: Transform = Transform { a: 0.001, b: 0.0, c: 0.0, d: 0.001, e: 0.0, f: 0.0 };

/// The width of a CID that neither `/W` nor `/DW` gives.
const DEFAULT_CID_WIDTH: f32 = 1000.0;

/// `/DW2` when a font has none: the origin 880 up, an advance of 1000 down.
const DEFAULT_VERTICAL: (f32, f32) = (880.0, -1000.0);

/// The most outline segments a font keeps, under 2 MB of them; past it
/// they are all forgotten, and read again as needed.
const MAX_OUTLINE_SEGMENTS: usize = 1 << 16;
/// What a kept font counts for its outlines, whatever it has gathered.
const OUTLINE_ALLOWANCE: u64 = 1 << 20;

/// `/Flags` bit 3: the font uses symbols outside the standard Latin set.
const FLAG_SYMBOLIC: i64 = 1 << 2;

// ========================================================================
// Data Structures
// ========================================================================

/// A font as a text operator uses it.
pub struct Font {
    /// The bytes reading the font decoded: its program, CMaps and maps.
    decoded_bytes: usize,
    /// From codes to glyphs and widths.
    mapping: Mapping,
    /// For a simple font, the Unicode of each code by its glyph name,
    /// where the encoding gives one.
    names: Option<Vec<Option<String>>>,
    /// Outlines drawn so far, by glyph.
    outlines: Mutex<Outlines>,
    program: Option<Program>,
    /// For a substitute, the widths its glyphs stretch to.
    stretch: Option<Stretch>,
    /// Whether the file embeds no program for the font, so a substitute stands in.
    substituted: bool,
    /// `/ToUnicode`: the text of each code, where the file gives it.
    to_unicode: Option<ToUnicode>,
    /// A Type 3 font's glyph procedures.
    type3: Option<Box<Type3>>,
}

/// The outlines a font keeps, by glyph.
#[derive(Default)]
struct Outlines {
    glyphs: HashMap<u32, Option<Arc<Path>>>,
    /// How many segments they have together.
    segments: usize,
}

/// The widths a substitute's glyphs are stretched to, so that each fills
/// the advance the file gives it.
struct Stretch {
    /// The width of a glyph no code of the font gives one, in text space.
    default: f32,
    /// Each glyph's width, the widest any code showing it has, in text
    /// space.
    widths: HashMap<u32, f32>,
}

/// A Type 3 font: glyphs drawn by content streams.
struct Type3 {
    /// From glyph space to text space.
    matrix: Transform,
    /// Each code's `/CharProcs` entry, as written.
    procs: Vec<Option<Object>>,
    /// `/Resources`, as written, for glyphs to draw with.
    resources: Option<Object>,
}

/// A Type 3 glyph to draw.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Type3Glyph<'a> {
    /// From glyph space to text space.
    pub(crate) matrix: Transform,
    /// The glyph's content stream, or a reference to it.
    pub(crate) procedure: &'a Object,
    /// The font's resources, as written.
    pub(crate) resources: Option<&'a Object>,
}

/// How a font maps codes.
enum Mapping {
    /// Type 0: multi-byte codes through a CMap to CIDs.
    Composite(Box<Composite>),
    /// Type 1, MMType1, TrueType and Type 3: one byte per code.
    Simple(Simple),
}

/// A Type 0 font and its CIDFont.
struct Composite {
    cid_glyphs: CidGlyphs,
    cmap: CMap,
    /// What a code says where `/ToUnicode` does not.
    code_text: CodeText,
    /// The width of a CID `/W` leaves out, in text space.
    default_width: f32,
    /// The vertical origin's height and the advance of vertical text, in
    /// text space: `/DW2`.
    vertical: VerticalDefault,
    /// `/W2`, sorted by first CID.
    vertical_widths: Vec<CidVerticalMetrics>,
    /// `/W`, sorted by first CID.
    widths: Vec<CidWidths>,
}

/// A simple font's glyph and advance for each byte.
struct Simple {
    /// The glyph of each code, where the font has one.
    glyphs: Vec<Option<u32>>,
    /// The advance of each code, in text space.
    widths: Vec<f32>,
}

/// What the codes of a Type 0 font say, by ISO 32000-2, 9.10.2.
#[derive(Clone, Copy)]
enum CodeText {
    /// The text of each CID in the font's character collection.
    #[cfg(feature = "cjk-cmaps")]
    Collection(&'static CollectionTexts),
    /// Nothing.
    Unknown,
    /// Each code is its text in UTF-16, as the collections' Unicode CMaps
    /// have it.
    Utf16,
}

/// How a CIDFont finds the glyph of a CID.
enum CidGlyphs {
    /// The CID is the glyph.
    Identity,
    /// A CID-keyed CFF program's charset.
    Lookup(HashMap<u32, u32>),
    /// `/CIDToGIDMap` as a stream: two bytes per CID.
    Map(Vec<u16>),
    /// `/CIDToGIDMap` into a CID-keyed CFF program, as FreeType reads it:
    /// the map's values are CIDs of the program, found by its charset.
    MapThroughCharset(MapThroughCharset),
    /// A substitute's glyphs, found by the Unicode value of each CID.
    Unicode(Box<UnicodeGlyphs>),
}

/// A `/CIDToGIDMap` whose values a CFF program's charset turns into
/// glyphs.
struct MapThroughCharset {
    /// The glyph of each CID of the program.
    charset: HashMap<u32, u32>,
    /// `/CIDToGIDMap`: two bytes per CID of the PDF font.
    map: Vec<u16>,
}

/// How a substitute for a CIDFont finds glyphs: a CID's
/// Unicode value from `/ToUnicode`, then the glyph named for it.
struct UnicodeGlyphs {
    /// The substitute's glyphs by Unicode value.
    glyphs: HashMap<u32, u32>,
    to_unicode: CidUnicode,
}

/// Where a substitute for a CIDFont finds a CID's Unicode value.
enum CidUnicode {
    /// A CJK collection's Latin CIDs: [`COLLECTION_LATIN_CHARS`] in order;
    /// its other glyphs, which the substitute lacks, are not drawn.
    Collection,
    /// The Mac glyph order, as a last resort when the file says nothing.
    MacOrder,
    /// `/ToUnicode` as a CMap program.
    Map(CMap),
    /// `/ToUnicode` names a predefined CMap: the CID is its own value.
    Own,
}

/// CIDs `first..=last` of one width.
#[derive(Clone, Copy, Debug)]
struct CidWidths {
    first: u32,
    last: u32,
    width: f32,
}

/// CIDs `first..=last` of one vertical advance and origin: `/W2`.
#[derive(Clone, Copy, Debug)]
struct CidVerticalMetrics {
    first: u32,
    last: u32,
    metrics: VerticalMetrics,
}

/// `/DW2`, the metrics of vertical text where `/W2` gives none.
#[derive(Clone, Copy, Debug)]
struct VerticalDefault {
    advance: f32,
    origin_y: f32,
}

/// Where a glyph of vertical text sits and how far it moves the pen.
#[derive(Clone, Copy, Debug)]
pub struct VerticalMetrics {
    /// The pen moves this far up, in text space; negative moves it down.
    pub advance: f32,
    /// The glyph's origin relative to the pen, in text space.
    pub origin: Point,
}

// ========================================================================
// Font
// ========================================================================

impl Font {
    /// Reads a font dictionary. A font this module cannot draw is still a
    /// font, with no glyphs and the widths it states.
    pub fn load(store: &Store, dict: &Dictionary) -> Result<Self> {
        let decoded = Cell::new(0);
        let to_unicode = read_to_unicode(store, dict, &decoded)?;
        let subtype = store.get_key(dict, b"Subtype")?;
        let mut font = match subtype.as_deref().and_then(|subtype| subtype.as_name().ok()) {
            Some(b"Type0") => Self::load_composite(store, dict, &decoded)?,
            Some(b"Type3") => Self::load_simple(store, dict, false, &decoded)?,
            Some(_) | None => Self::load_simple(store, dict, true, &decoded)?,
        };
        font.to_unicode = to_unicode;
        font.decoded_bytes = decoded.get();
        Ok(font)
    }

    /// The bytes reading the font decoded from the file.
    pub(crate) fn decoded_bytes(&self) -> usize {
        self.decoded_bytes
    }

    /// About what keeping the font takes, with the outlines it gathers.
    pub(crate) fn kept_bytes(&self) -> u64 {
        u64::try_from(self.decoded_bytes).unwrap_or(u64::MAX).saturating_add(OUTLINE_ALLOWANCE)
    }

    /// Whether the file embeds no program for the font, so a substitute stands in,
    /// whose glyphs another renderer may draw differently.
    #[must_use]
    pub fn is_substitute(&self) -> bool {
        self.substituted
    }

    /// A simple font; `drawn` is false for Type 3, which has no program.
    fn load_simple(store: &Store, dict: &Dictionary, drawn: bool, decoded: &Cell<usize>) -> Result<Self> {
        let descriptor = descriptor(store, dict)?;
        let flags = store.get_key(&descriptor, b"Flags")?.and_then(|flags| flags.as_integer().ok()).unwrap_or(0);
        let mut substituted = false;
        let program = if drawn {
            let subtype = store.get_key(dict, b"Subtype")?;
            let type1 = subtype.as_deref().is_some_and(|subtype| subtype.as_name().is_ok_and(|name| name == b"Type1"));
            match Program::load(store, &descriptor, decoded)? {
                Some(program) if type1 => Some(program.for_type1()),
                Some(program) => Some(program),
                None => {
                    substituted = true;
                    substitute_program(store, dict, &descriptor, flags, NameSays::FamilyAndStyle)?
                }
            }
        } else {
            None
        };
        let encoding = FontEncoding::read(store, dict)?;
        let own_encoding = if drawn && (substituted || program.is_none()) {
            with_request(store, dict, &descriptor, flags, NameSays::FamilyAndStyle, symbol_encoding)?
        } else {
            None
        };
        let glyphs = match &program {
            // An embedded TrueType program draws glyph 0, `.notdef`, for a
            // code that finds no glyph, as FreeType gives it to MuPDF.
            Some(program) if program.is_sfnt() && !substituted => {
                select_glyphs(program, &encoding, own_encoding, flags & FLAG_SYMBOLIC != 0)
                    .into_iter()
                    .map(|glyph| glyph.or(Some(NOTDEF_GLYPH)))
                    .collect()
            }
            Some(program) => select_glyphs(program, &encoding, own_encoding, flags & FLAG_SYMBOLIC != 0),
            None => vec![None; CODE_COUNT],
        };
        let type3 = if drawn { None } else { Type3::read(store, dict, &encoding)?.map(Box::new) };
        // Type 3 widths are in glyph space, which the font matrix scales.
        let scale = type3.as_ref().map_or(WIDTH_SCALE, |type3| type3.matrix.a);
        // With no program, as when the substitutes are left out of the
        // build, a font still advances by the substitute's built-in widths.
        let own_advances = || match &program {
            Some(program) => Ok(glyphs.iter().map(|glyph| glyph.and_then(|glyph| program.advance(glyph))).collect()),
            None if drawn => with_request(store, dict, &descriptor, flags, NameSays::FamilyAndStyle, |request| {
                substitute_widths(request, encoding.names(None).as_ref())
            }),
            None => Ok(vec![None; CODE_COUNT]),
        };
        let widths = read_widths(store, dict, &descriptor, own_advances, scale)?;
        let stretch = (substituted && is_stretched(store, dict)?).then(|| Stretch::for_simple(&glyphs, &widths));
        let mapping = Mapping::Simple(Simple { glyphs, widths });
        let symbolic = flags & FLAG_SYMBOLIC != 0;
        let names = match own_encoding {
            Some(own) => encoding.names(Some(own)),
            None => unicode_names(program.as_ref(), &encoding, symbolic, drawn, substituted),
        };
        let text_for = |name: &str| own_encoding.map_or_else(|| text_for_name(name), |own| own.text_for_name(name));
        let names = names.map(|names| names.iter().map(|name| name.as_deref().and_then(text_for)).collect());
        Ok(Self {
            decoded_bytes: 0,
            mapping,
            names,
            outlines: Mutex::default(),
            program,
            stretch,
            substituted,
            to_unicode: None,
            type3,
        })
    }

    /// A Type 0 font: its CMap and its one descendant CIDFont.
    fn load_composite(store: &Store, dict: &Dictionary, decoded: &Cell<usize>) -> Result<Self> {
        let cmap = match store.get_key(dict, b"Encoding")? {
            Some(encoding) => CMap::read(store, &encoding, decoded)?,
            None => CMap::identity(false),
        };
        let descendants = store.get_key(dict, b"DescendantFonts")?;
        let descendant = match descendants.as_deref().and_then(|fonts| fonts.as_array().ok()?.first()) {
            Some(descendant) => store.resolve(descendant)?.as_dict().cloned().unwrap_or_default(),
            None => Dictionary::new(),
        };
        let descriptor = descriptor(store, &descendant)?;
        let mut program = Program::load(store, &descriptor, decoded)?;
        // Whether the file carries the program, before a substitute stands in.
        let embedded = program.is_some();
        let substituted = match program {
            Some(_) => None,
            None => substitute_cid_font(store, dict, &descendant, &descriptor, decoded)?,
        };
        let stretched =
            substituted.as_ref().is_some_and(|(_, glyphs)| !matches!(glyphs.to_unicode, CidUnicode::Collection));
        let cid_glyphs = match (substituted, store.get_key(&descendant, b"CIDToGIDMap")?) {
            (Some((substitute, glyphs)), _) => {
                program = Some(substitute);
                CidGlyphs::Unicode(Box::new(glyphs))
            }
            (None, Some(map)) if map.as_stream().is_ok() => {
                let data = decode_counted(store, map.as_stream()?, decoded)?;
                let map = data.as_chunks::<2>().0.iter().map(|pair| u16::from_be_bytes(*pair)).collect();
                match program.as_ref().and_then(Program::cid_glyphs) {
                    Some(charset) => CidGlyphs::MapThroughCharset(MapThroughCharset { charset, map }),
                    None => CidGlyphs::Map(map),
                }
            }
            (None, Some(_) | None) => {
                program.as_ref().and_then(Program::cid_glyphs).map_or(CidGlyphs::Identity, CidGlyphs::Lookup)
            }
        };
        let composite = Composite {
            cid_glyphs,
            cmap,
            code_text: CodeText::read(store, dict, &descendant)?,
            default_width: read_number(store, &descendant, b"DW")?.unwrap_or(DEFAULT_CID_WIDTH) * WIDTH_SCALE,
            vertical: read_vertical_default(store, &descendant)?,
            vertical_widths: read_cid_vertical_metrics(store, &descendant)?,
            widths: read_cid_widths(store, &descendant)?,
        };
        let stretch = stretched.then(|| Stretch::for_composite(&composite));
        let mapping = Mapping::Composite(Box::new(composite));
        Ok(Self {
            decoded_bytes: 0,
            mapping,
            names: None,
            outlines: Mutex::default(),
            program,
            stretch,
            substituted: !embedded,
            to_unicode: None,
            type3: None,
        })
    }

    /// What `code` says: the text `/ToUnicode` gives it, else, for a
    /// simple font, the Unicode of the glyph its encoding names, and for a
    /// composite one, that of its CID in a CJK character collection.
    #[must_use]
    pub fn unicode(&self, code: Code) -> Option<&str> {
        if let Some(text) = self.to_unicode.as_ref().and_then(|map| map.get(code)) {
            return Some(text);
        }
        match &self.mapping {
            Mapping::Composite(composite) => match composite.code_text {
                #[cfg(feature = "cjk-cmaps")]
                CodeText::Collection(texts) => texts.get(composite.cmap.cid(code)),
                CodeText::Unknown => None,
                CodeText::Utf16 => utf16_code(code).map(text_of_char),
            },
            Mapping::Simple(_) => {
                let index = usize::try_from(code.value).ok()?;
                self.names.as_ref()?.get(index)?.as_deref()
            }
        }
    }

    /// Splits a string into the codes it shows.
    pub fn codes<'a>(&'a self, bytes: &'a [u8]) -> impl Iterator<Item = Code> + 'a {
        let mut rest = bytes;
        std::iter::from_fn(move || {
            let first = *rest.first()?;
            let code = match &self.mapping {
                Mapping::Composite(composite) => composite.cmap.next_code(rest),
                Mapping::Simple(_) => Code { len: 1, value: u32::from(first) },
            };
            rest = &rest[usize::from(code.len)..];
            Some(code)
        })
    }

    /// The advance of `code` in text space, before spacing and scaling.
    #[must_use]
    pub fn width(&self, code: Code) -> f32 {
        match &self.mapping {
            Mapping::Composite(composite) => composite.width(composite.cmap.cid(code)),
            Mapping::Simple(simple) => {
                usize::try_from(code.value).ok().and_then(|code| simple.widths.get(code)).copied().unwrap_or(0.0)
            }
        }
    }

    /// For a font that writes vertically, where `code` sits and how far it
    /// moves the pen; `None` for horizontal writing.
    #[must_use]
    pub fn vertical_metrics(&self, code: Code) -> Option<VerticalMetrics> {
        let Mapping::Composite(composite) = &self.mapping else { return None };
        if !composite.cmap.vertical {
            return None;
        }
        Some(composite.vertical_metrics(composite.cmap.cid(code)))
    }

    /// Whether text in this font runs top to bottom.
    #[must_use]
    pub fn is_vertical(&self) -> bool {
        matches!(&self.mapping, Mapping::Composite(composite) if composite.cmap.vertical)
    }

    /// The outline of `code` in text space, or `None` if it draws nothing.
    #[must_use]
    pub fn outline(&self, code: Code) -> Option<Arc<Path>> {
        let glyph = self.glyph(code)?;
        let program = self.program.as_ref()?;
        let lock = || self.outlines.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = lock().glyphs.get(&glyph) {
            return known.clone();
        }
        // Read without the lock, which pages drawn at once share.
        let outline = program.outline(glyph).filter(|path| !path.is_empty()).map(|outline| {
            let scale = self.stretch.as_ref().and_then(|stretch| stretch.scale(program, glyph));
            Arc::new(match scale {
                Some(scale) => outline.transformed(Transform { a: scale, ..Transform::IDENTITY }),
                None => outline,
            })
        });
        lock().keep(glyph, outline.clone());
        outline
    }

    /// The procedure that draws `code`, for a Type 3 font.
    pub(crate) fn type3_glyph(&self, code: Code) -> Option<Type3Glyph<'_>> {
        let type3 = self.type3.as_deref()?;
        let procedure = type3.procs.get(usize::try_from(code.value).ok()?)?.as_ref()?;
        Some(Type3Glyph { matrix: type3.matrix, procedure, resources: type3.resources.as_ref() })
    }

    fn glyph(&self, code: Code) -> Option<u32> {
        match &self.mapping {
            Mapping::Composite(composite) => composite.cid_glyphs.glyph(composite.cmap.cid(code)),
            Mapping::Simple(simple) => *usize::try_from(code.value).ok().and_then(|code| simple.glyphs.get(code))?,
        }
    }
}

impl CodeText {
    /// What a Type 0 font's `/Encoding` and its CIDFont's
    /// `/CIDSystemInfo` say of its codes.
    fn read(store: &Store, font: &Dictionary, descendant: &Dictionary) -> Result<Self> {
        let encoding = store.get_key(font, b"Encoding")?;
        if encoding.as_deref().and_then(|encoding| encoding.as_name().ok()).is_some_and(is_unicode_cmap) {
            return Ok(Self::Utf16);
        }
        #[cfg(feature = "cjk-cmaps")]
        if let Some(texts) = read_ordering(store, descendant)?.as_deref().and_then(collection_texts) {
            return Ok(Self::Collection(texts));
        }
        #[cfg(not(feature = "cjk-cmaps"))]
        let _ = descendant;
        Ok(Self::Unknown)
    }
}

/// The character `code` is in UTF-16: a unit, or a surrogate pair.
fn utf16_code(code: Code) -> Option<char> {
    let [a, b, c, d] = code.value.to_be_bytes();
    let units = [u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])];
    char::decode_utf16(units.into_iter().skip(usize::from(code.len <= UTF16_UNIT_LEN))).next()?.ok()
}

/// `character` as text that outlives any font, so that a font lends the
/// text of a code it keeps no table for: a slice of all of its plane's
/// characters in order, written out when one of them is first asked for.
fn text_of_char(character: char) -> &'static str {
    static PLANES: [OnceLock<String>; PLANE_COUNT] = [const { OnceLock::new() }; PLANE_COUNT];
    let value = u32::from(character);
    let start = value & !u32::from(u16::MAX);
    let plane = PLANES[value as usize >> u16::BITS]
        .get_or_init(|| (start..=start | u32::from(u16::MAX)).filter_map(char::from_u32).collect());
    // UTF-8 takes one, two, three or four bytes, by where the value lies;
    // the surrogates, which are no characters, are left out.
    let (len, offset) = match value {
        0..0x80 => (1, value),
        0x80..0x800 => (2, 0x80 + (value - 0x80) * 2),
        0x800..0xD800 => (3, 0xF80 + (value - 0x800) * 3),
        0xE000..0x1_0000 => (3, 0xF80 + (value - 0x1000) * 3),
        _ => (4, (value - start) * 4),
    };
    &plane[offset as usize..][..len]
}

impl CidGlyphs {
    fn glyph(&self, cid: u32) -> Option<u32> {
        match self {
            Self::Identity => Some(cid),
            Self::Lookup(glyphs) => glyphs.get(&cid).copied(),
            Self::Map(glyphs) => map_cid(glyphs, cid),
            Self::MapThroughCharset(mapped) => mapped.charset.get(&map_cid(&mapped.map, cid)?).copied(),
            Self::Unicode(unicode) => {
                let value = match &unicode.to_unicode {
                    CidUnicode::Collection => {
                        let value = COLLECTION_LATIN_CHARS.start() + cid.checked_sub(FIRST_LATIN_CID)?;
                        COLLECTION_LATIN_CHARS.contains(&value).then_some(value)?
                    }
                    CidUnicode::MacOrder => {
                        u32::from(*usize::try_from(cid).ok().and_then(|cid| MAC_GLYPH_UNICODES.get(cid))?)
                    }
                    CidUnicode::Map(to_unicode) => to_unicode.cid(Code { len: IDENTITY_CODE_LEN, value: cid }),
                    CidUnicode::Own => cid,
                };
                unicode.glyphs.get(&value).copied()
            }
        }
    }
}

impl Stretch {
    /// Each glyph's width from the codes that show it.
    fn for_simple(glyphs: &[Option<u32>], widths: &[f32]) -> Self {
        let mut stretch = Self { default: 0.0, widths: HashMap::new() };
        for (glyph, &width) in glyphs.iter().zip(widths) {
            if let Some(glyph) = glyph {
                stretch.widen(*glyph, width);
            }
        }
        stretch
    }

    /// Each glyph's width from the CIDs `/W` gives widths, as far as
    /// [`MAX_STRETCH_CIDS`] of them; any other glyph takes `/DW`.
    fn for_composite(composite: &Composite) -> Self {
        let mut stretch = Self { default: composite.default_width, widths: HashMap::new() };
        let cids = composite.widths.iter().flat_map(|range| (range.first..=range.last).map(|cid| (cid, range.width)));
        for (cid, width) in cids.take(MAX_STRETCH_CIDS) {
            if let Some(glyph) = composite.cid_glyphs.glyph(cid) {
                stretch.widen(glyph, width);
            }
        }
        stretch
    }

    fn widen(&mut self, glyph: u32, width: f32) {
        let entry = self.widths.entry(glyph).or_insert(width);
        *entry = entry.max(width);
    }

    /// How much wider `glyph` draws than `program` makes it, if both
    /// widths are known and positive.
    fn scale(&self, program: &Program, glyph: u32) -> Option<f32> {
        let width = self.widths.get(&glyph).copied().unwrap_or(self.default);
        let advance = program.advance(glyph)?;
        (width > 0.0 && advance > 0.0).then(|| width / advance)
    }
}

impl fmt::Debug for Font {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let composite = matches!(self.mapping, Mapping::Composite(_));
        f.debug_struct("Font")
            .field("composite", &composite)
            .field("embedded", &self.program.is_some())
            .finish_non_exhaustive()
    }
}

impl Type3 {
    /// The glyph procedures of each code, by the names the encoding gives.
    fn read(store: &Store, dict: &Dictionary, encoding: &FontEncoding) -> Result<Option<Self>> {
        let matrix =
            store.get_key(dict, b"FontMatrix")?.and_then(|matrix| read_matrix(&matrix)).unwrap_or(DEFAULT_TYPE3_MATRIX);
        let Some(procs) = store.get_key(dict, b"CharProcs")? else { return Ok(None) };
        let Ok(procs) = procs.as_dict() else { return Ok(None) };
        let names = encoding.names(None).unwrap_or_else(|| vec![None; CODE_COUNT]);
        let procs = names.iter().map(|name| procs.get(name.as_deref()?.as_bytes()).cloned()).collect();
        Ok(Some(Self { matrix, procs, resources: dict.get(b"Resources").cloned() }))
    }
}

impl Composite {
    /// The width of `cid`, found by a binary search of
    /// the ranges by first CID, which can step past a range holding `cid`
    /// when ranges overlap, and then gives `/DW`.
    fn width(&self, cid: u32) -> f32 {
        // Inclusive bounds fix where the probes fall, and so which of two
        // overlapping ranges gives the width.
        let (mut low, mut high) = (0_usize, self.widths.len());
        while low < high {
            let middle = usize::midpoint(low, high - 1);
            let widths = self.widths[middle];
            if cid < widths.first {
                high = middle;
            } else if cid > widths.last {
                low = middle + 1;
            } else {
                return widths.width;
            }
        }
        self.default_width
    }

    /// The vertical metrics of `cid`: from `/W2` if listed, else `/DW2`
    /// centered horizontally on the glyph's width.
    fn vertical_metrics(&self, cid: u32) -> VerticalMetrics {
        let (mut low, mut high) = (0_usize, self.vertical_widths.len());
        while low < high {
            let middle = usize::midpoint(low, high - 1);
            let entry = self.vertical_widths[middle];
            if cid < entry.first {
                high = middle;
            } else if cid > entry.last {
                low = middle + 1;
            } else {
                return entry.metrics;
            }
        }
        let width = self.width(cid);
        VerticalMetrics { advance: self.vertical.advance, origin: Point { x: width / 2.0, y: self.vertical.origin_y } }
    }
}

/// The value `/CIDToGIDMap`, as `map`, gives `cid`.
fn map_cid(map: &[u16], cid: u32) -> Option<u32> {
    usize::try_from(cid).ok().and_then(|cid| map.get(cid)).map(|&glyph| u32::from(glyph))
}

fn descriptor(store: &Store, dict: &Dictionary) -> Result<Dictionary> {
    Ok(match store.get_key(dict, b"FontDescriptor")? {
        Some(descriptor) => descriptor.as_dict().cloned().unwrap_or_default(),
        None => Dictionary::new(),
    })
}

/// The standard font that stands in for a CIDFont with no program, and
/// how it finds glyphs. Only a font whose codes are its CIDs
/// (`Identity-H` or `-V`) gets one. A font of a CJK collection, whose
/// fonts this crate lacks, gets one for its Latin glyphs alone, where its
/// CMap is Identity or the collection's Unicode CMap and so finds them:
/// the CJK face's, unstretched, so they keep the face's own widths.
fn substitute_cid_font(
    store: &Store,
    font: &Dictionary,
    descendant: &Dictionary,
    descriptor: &Dictionary,
    decoded: &Cell<usize>,
) -> Result<Option<(Program, UnicodeGlyphs)>> {
    let encoding = store.get_key(font, b"Encoding")?;
    let encoding = encoding.as_deref().and_then(|encoding| encoding.as_name().ok());
    let identity = encoding.is_some_and(|name| name.starts_with(IDENTITY_PREFIX));
    let unicode = encoding.is_some_and(is_unicode_cmap);
    let ordering = read_ordering(store, descendant)?;
    let cjk = ordering.is_some_and(|ordering| CJK_ORDERINGS.contains(&ordering.as_slice()));
    let to_unicode = store.get_key(font, b"ToUnicode")?;
    let to_unicode = match to_unicode.as_deref() {
        _ if cjk => CidUnicode::Collection,
        Some(stream @ Object::Stream(_)) => CidUnicode::Map(CMap::read(store, stream, decoded)?),
        Some(Object::Name(_)) => CidUnicode::Own,
        Some(_) | None => CidUnicode::MacOrder,
    };
    if !(identity || cjk && unicode) {
        return Ok(None);
    }
    let flags = store.get_key(descriptor, b"Flags")?.and_then(|flags| flags.as_integer().ok()).unwrap_or(0);
    let program = if cjk {
        cjk_latin().map(|data| Program::Cff(Bytes::from_static(data)))
    } else {
        substitute_program(store, descendant, descriptor, flags, NameSays::Style)?
    };
    let Some(program) = program else { return Ok(None) };
    let glyphs = program.glyphs_by_unicode();
    Ok(Some((program, UnicodeGlyphs { glyphs, to_unicode })))
}

/// The `/Ordering` of a CIDFont's `/CIDSystemInfo`: which character
/// collection its CIDs are of.
fn read_ordering(store: &Store, descendant: &Dictionary) -> Result<Option<Vec<u8>>> {
    let info =
        store.get_key(descendant, b"CIDSystemInfo")?.and_then(|info| info.as_dict().ok().cloned()).unwrap_or_default();
    let ordering = store.get_key(&info, b"Ordering")?;
    Ok(ordering.as_deref().and_then(|ordering| match ordering {
        Object::String(string) => Some(string.bytes.to_vec()),
        Object::Name(name) => Some(name.as_bytes().to_vec()),
        Object::Array(_)
        | Object::Boolean(_)
        | Object::Dictionary(_)
        | Object::Integer(_)
        | Object::Null
        | Object::Real(_)
        | Object::Reference(_)
        | Object::Stream(_) => None,
    }))
}

/// Whether a simple font's substitute is stretched to its widths: it is,
/// unless the font lacks a descriptor or is named as one of the standard
/// 14, which is loaded as that font unchanged.
fn is_stretched(store: &Store, dict: &Dictionary) -> Result<bool> {
    let name = store.get_key(dict, b"BaseFont")?;
    let name = name.as_deref().and_then(|name| name.as_name().ok()).map(String::from_utf8_lossy);
    Ok(has_descriptor(store, dict)? && !name.is_some_and(|name| is_standard_name(&name)))
}

/// Whether `dict` has a `/FontDescriptor` dictionary.
fn has_descriptor(store: &Store, dict: &Dictionary) -> Result<bool> {
    Ok(store.get_key(dict, b"FontDescriptor")?.is_some_and(|descriptor| descriptor.as_dict().is_ok()))
}

/// The standard font that stands in for a font with no program, found by
/// what its name says beside its descriptor.
fn substitute_program(
    store: &Store,
    dict: &Dictionary,
    descriptor: &Dictionary,
    flags: i64,
    name_says: NameSays,
) -> Result<Option<Program>> {
    with_request(store, dict, descriptor, flags, name_says, |request| {
        let mut missing = MissingFont::new(request.base_font, standard_font(request));
        missing.flags = request.flags;
        missing.italic_angle = request.italic_angle;
        missing.weight = request.weight;
        let provided =
            store.font_source().and_then(|source| source.font(&missing)).and_then(|data| Program::provided(&data));
        provided.or_else(|| substitute(request).map(|data| Program::Cff(Bytes::from_static(data))))
    })
}

/// Calls `use_request` with what a missing font is known by: its name and
/// its descriptor, as far as `name_says`.
/// A font with neither a descriptor nor a standard name is known as
/// [`UNDESCRIBED_FONT`].
fn with_request<T>(
    store: &Store,
    dict: &Dictionary,
    descriptor: &Dictionary,
    flags: i64,
    name_says: NameSays,
    use_request: impl FnOnce(&FontRequest<'_>) -> T,
) -> Result<T> {
    let name = store.get_key(dict, b"BaseFont")?;
    let name = name.as_deref().and_then(|name| name.as_name().ok()).map(String::from_utf8_lossy);
    let base_font = name.as_deref().unwrap_or_default();
    let name = if has_descriptor(store, dict)? || is_standard_name(base_font) { base_font } else { UNDESCRIBED_FONT };
    let number = |key: &[u8]| -> Result<Option<f64>> {
        Ok(store.get_key(descriptor, key)?.and_then(|value| value.as_number().ok()))
    };
    let request = FontRequest {
        base_font,
        name_says,
        flags,
        italic_angle: number(b"ItalicAngle")?.unwrap_or(0.0),
        name,
        weight: number(b"FontWeight")?,
    };
    Ok(use_request(&request))
}

// ========================================================================
// Outlines
// ========================================================================

impl Outlines {
    fn keep(&mut self, glyph: u32, outline: Option<Arc<Path>>) {
        self.segments += outline.as_ref().map_or(0, |path| path.elements().len());
        if self.segments > MAX_OUTLINE_SEGMENTS {
            *self = Self::default();
            self.segments = outline.as_ref().map_or(0, |path| path.elements().len());
        }
        self.glyphs.insert(glyph, outline);
    }
}

// ========================================================================
// Glyph selection
// ========================================================================

/// The glyph of every code, by the rules of ISO 32000-2, 9.6.5.
/// `own_encoding` is a substitute's, where it is not the standard one.
fn select_glyphs(
    program: &Program,
    encoding: &FontEncoding,
    own_encoding: Option<BaseEncoding>,
    symbolic: bool,
) -> Vec<Option<u32>> {
    if program.is_sfnt() {
        return select_sfnt_glyphs(program, encoding, symbolic);
    }
    // A Type 1 or CFF program: by name where the PDF encoding names the
    // code, else by the program's own encoding.
    let names = [encoding.names(None), own_encoding.map(BaseEncoding::names)];
    (0..=u8::MAX)
        .map(|code| {
            let find = |names: &GlyphNames| program.glyph_by_name(names[usize::from(code)].as_deref()?);
            names.iter().flatten().find_map(find).or_else(|| program.builtin_glyph(code))
        })
        .collect()
}

/// The glyph name of every code of a simple font, for what the code says
/// in Unicode. Where the file names none, an embedded Type 1 or CFF
/// program's own encoding does, as TeX's fonts need, and the standard
/// encoding a code it leaves out; a symbolic TrueType font is read by the
/// Mac Roman order its symbol table follows. A Type 3 font has only the
/// names its `/Differences` give.
fn unicode_names(
    program: Option<&Program>,
    encoding: &FontEncoding,
    symbolic: bool,
    drawn: bool,
    substituted: bool,
) -> Option<GlyphNames> {
    if encoding.base.is_none()
        && !substituted
        && let Some(names) = program.and_then(Program::builtin_names)
    {
        let names = names.into_iter().zip(BaseEncoding::Standard.names()).map(|(own, standard)| own.or(standard));
        return Some(encoding.renamed(names.collect()));
    }
    let base = match program {
        None if !drawn => None,
        Some(program) if symbolic && encoding.base.is_none() && program.is_sfnt() => Some(BaseEncoding::MacRoman),
        // A drawn font with no program, its substitute left out of the
        // build, is read as the bare CFF substitute would be.
        Some(_) | None => Some(BaseEncoding::Standard),
    };
    encoding.names(base)
}

/// The font's `/ToUnicode`, read as the text of its codes; the bytes
/// decoded are added to `decoded`.
fn read_to_unicode(store: &Store, dict: &Dictionary, decoded: &Cell<usize>) -> Result<Option<ToUnicode>> {
    let Some(stream) = store.get_key(dict, b"ToUnicode")? else { return Ok(None) };
    match stream.as_stream() {
        Ok(stream) => {
            let data = decode_counted(store, stream, decoded)?;
            Ok(Some(ToUnicode::parse(&data, store.limits())))
        }
        Err(_) => Ok(None),
    }
}

/// TrueType and OpenType programs map codes through their cmaps: a
/// nonsymbolic font through Unicode from the glyph names, a symbolic one
/// through its symbol or Mac Roman cmap.
fn select_sfnt_glyphs(program: &Program, encoding: &FontEncoding, symbolic: bool) -> Vec<Option<u32>> {
    let names: Option<GlyphNames> = if symbolic && encoding.base.is_none() {
        encoding.names(None)
    } else {
        encoding.names(Some(BaseEncoding::Standard))
    };
    (0..=u8::MAX)
        .map(|code| {
            let name = names.as_ref().and_then(|names| names[usize::from(code)].as_deref());
            let by_name = name.and_then(|name| {
                unicode_for_name(name)
                    .and_then(|unicode| program.unicode_glyph(unicode))
                    .or_else(|| program.glyph_by_name(name))
            });
            by_name.or_else(|| program.symbolic_glyph(code))
        })
        .collect()
}

// ========================================================================
// Widths
// ========================================================================

#[expect(clippy::cast_possible_truncation, reason = "widths are f32")]
fn read_number(store: &Store, dict: &Dictionary, key: &[u8]) -> Result<Option<f32>> {
    Ok(store.get_key(dict, key)?.and_then(|value| value.as_number().ok()).map(|value| value as f32))
}

/// `/W`: runs of `c [w1 w2 ...]` and `c_first c_last w`, in thousandths.
fn read_cid_widths(store: &Store, descendant: &Dictionary) -> Result<Vec<CidWidths>> {
    let Some(array) = store.get_key(descendant, b"W")? else { return Ok(Vec::new()) };
    let items: Vec<Object> = array
        .as_array()
        .unwrap_or_default()
        .iter()
        .map(|item| store.resolve(item).map(|item| Object::clone(&item)))
        .collect::<Result<_>>()?;
    #[expect(clippy::cast_possible_truncation, reason = "widths are f32")]
    let width = |object: &Object| object.as_number().ok().map(|value| value as f32 * WIDTH_SCALE);
    let cid = |object: &Object| object.as_integer().ok().and_then(|cid| u32::try_from(cid).ok());
    let mut out = Vec::new();
    let mut rest = items.as_slice();
    while let [first, next, tail @ ..] = rest {
        let Some(first) = cid(first) else { break };
        if let Object::Array(each) = next {
            for (offset, item) in (0u32..).zip(each.iter()) {
                let Some(value) = width(&*store.resolve(item)?) else { continue };
                let at = first.saturating_add(offset);
                out.push(CidWidths { first: at, last: at, width: value });
            }
            rest = tail;
        } else {
            let [w, tail @ ..] = tail else { break };
            if let (Some(last), Some(value)) = (cid(next), width(w)) {
                out.push(CidWidths { first, last, width: value });
            }
            rest = tail;
        }
    }
    out.sort_by_key(|widths| widths.first);
    Ok(out)
}

/// `/W2`: runs of `c [w1y vx vy ...]` and `c_first c_last w1y vx vy`, in
/// thousandths.
fn read_cid_vertical_metrics(store: &Store, descendant: &Dictionary) -> Result<Vec<CidVerticalMetrics>> {
    let Some(array) = store.get_key(descendant, b"W2")? else { return Ok(Vec::new()) };
    let items: Vec<Object> = array
        .as_array()
        .unwrap_or_default()
        .iter()
        .map(|item| store.resolve(item).map(|item| Object::clone(&item)))
        .collect::<Result<_>>()?;
    #[expect(clippy::cast_possible_truncation, reason = "metrics are f32")]
    let metric = |object: &Object| object.as_number().ok().map(|value| value as f32 * WIDTH_SCALE);
    let cid = |object: &Object| object.as_integer().ok().and_then(|cid| u32::try_from(cid).ok());
    let mut out = Vec::new();
    let mut rest = items.as_slice();
    while let [first, next, tail @ ..] = rest {
        let Some(first) = cid(first) else { break };
        if let Object::Array(each) = next {
            for (offset, [advance, origin_x, origin_y]) in (0u32..).zip(each.as_chunks::<3>().0) {
                let Some(advance) = metric(&*store.resolve(advance)?) else { continue };
                let Some(origin_x) = metric(&*store.resolve(origin_x)?) else { continue };
                let Some(origin_y) = metric(&*store.resolve(origin_y)?) else { continue };
                let at = first.saturating_add(offset);
                let metrics = VerticalMetrics { advance, origin: Point { x: origin_x, y: origin_y } };
                out.push(CidVerticalMetrics { first: at, last: at, metrics });
            }
            rest = tail;
        } else {
            let [advance, origin_x, origin_y, tail @ ..] = tail else { break };
            if let (Some(last), Some(advance), Some(origin_x), Some(origin_y)) =
                (cid(next), metric(advance), metric(origin_x), metric(origin_y))
            {
                let metrics = VerticalMetrics { advance, origin: Point { x: origin_x, y: origin_y } };
                out.push(CidVerticalMetrics { first, last, metrics });
            }
            rest = tail;
        }
    }
    out.sort_by_key(|entry| entry.first);
    Ok(out)
}

#[expect(clippy::many_single_char_names, reason = "the matrix entries as the standard names them")]
fn read_matrix(object: &Object) -> Option<Transform> {
    #[expect(clippy::cast_possible_truncation, reason = "geometry is f32")]
    let values: Vec<f32> = object
        .as_array()
        .ok()?
        .iter()
        .map(|value| value.as_number().ok().map(|value| value as f32))
        .collect::<Option<_>>()?;
    let [a, b, c, d, e, f] = values.try_into().ok()?;
    Some(Transform { a, b, c, d, e, f })
}

/// `/DW2 [v_y w1]`, default `[880 -1000]`.
fn read_vertical_default(store: &Store, descendant: &Dictionary) -> Result<VerticalDefault> {
    let values = store.get_key(descendant, b"DW2")?;
    #[expect(clippy::cast_possible_truncation, reason = "metrics are f32")]
    let pair = values.as_deref().and_then(|values| match values.as_array().ok()? {
        [origin, advance] => Some((origin.as_number().ok()? as f32, advance.as_number().ok()? as f32)),
        _ => None,
    });
    let (origin, advance) = pair.unwrap_or(DEFAULT_VERTICAL);
    Ok(VerticalDefault { advance: advance * WIDTH_SCALE, origin_y: origin * WIDTH_SCALE })
}

/// The advance of every code: `/Widths` from `/FirstChar`, `/MissingWidth`
/// for the codes it leaves out, or for a font with no `/Widths` the
/// advances `own_advances` gives, in ems, read only then.
fn read_widths(
    store: &Store,
    dict: &Dictionary,
    descriptor: &Dictionary,
    own_advances: impl FnOnce() -> Result<Vec<Option<f32>>>,
    scale: f32,
) -> Result<Vec<f32>> {
    #[expect(clippy::cast_possible_truncation, reason = "widths are f32")]
    let number = |object: &Object| -> Result<Option<f32>> {
        Ok(store.resolve(object)?.as_number().ok().map(|value| value as f32))
    };
    let missing = match store.get_key(descriptor, b"MissingWidth")? {
        Some(width) => number(&width)?.unwrap_or(0.0) * scale,
        None => 0.0,
    };
    let Some(widths) = store.get_key(dict, b"Widths")? else {
        return Ok(own_advances()?.into_iter().map(|advance| advance.unwrap_or(missing)).collect());
    };
    let first = store.get_key(dict, b"FirstChar")?.and_then(|first| first.as_integer().ok()).unwrap_or(0);
    let mut out = vec![missing; CODE_COUNT];
    for (index, width) in widths.as_array().unwrap_or_default().iter().enumerate() {
        let code = i64::try_from(index).ok().and_then(|index| first.checked_add(index));
        let Some(slot) = code.and_then(|code| usize::try_from(code).ok()).and_then(|code| out.get_mut(code)) else {
            continue;
        };
        if let Some(width) = number(width)? {
            *slot = width * scale;
        }
    }
    Ok(out)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    #[cfg(feature = "standard-fonts")]
    use crate::internal::core::model::{FontSource, StandardFont};
    use crate::internal::core::syntax::{Name, Stream};

    use crate::internal::content::font::program::type1_program;

    use super::*;

    fn dict(entries: impl IntoIterator<Item = (&'static [u8], Object)>) -> Dictionary {
        entries.into_iter().map(|(key, value)| (Name::from(key), value)).collect()
    }

    #[test]
    fn test_embedded_truetype_draws_notdef_for_a_code_without_a_glyph() {
        // Flag bit 6: a font of the standard Latin set.
        const NONSYMBOLIC: i64 = 1 << 5;
        let mut store = Store::new(Limits::default());
        let program =
            Stream::new(Dictionary::new(), include_bytes!("../../../../tests/fonts/NotoSansAscii.ttf").to_vec());
        let program = store.insert(Object::Stream(program));
        let descriptor =
            dict([(&b"Flags"[..], Object::Integer(NONSYMBOLIC)), (b"FontFile2", Object::Reference(program))]);
        let font = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"TrueType"))),
            (b"BaseFont", Object::Name(Name::from(b"NotoSans"))),
            (b"Encoding", Object::Name(Name::from(b"WinAnsiEncoding"))),
            (b"FontDescriptor", Object::Dictionary(descriptor)),
        ]);
        let Mapping::Simple(simple) = Font::load(&store, &font).unwrap().mapping else { panic!("not simple") };
        // The euro sign, which the ASCII program lacks, draws `.notdef`.
        assert_eq!(simple.glyphs[0x80], Some(NOTDEF_GLYPH));
        assert_ne!(simple.glyphs[usize::from(b'A')], Some(NOTDEF_GLYPH));
    }

    #[test]
    fn test_type1_code_says_what_the_programs_own_encoding_names() {
        // As TeX's fonts do, the program puts a ligature on code 12, where
        // the standard encoding has nothing, and a letter on another's code.
        let mut store = Store::new(Limits::default());
        let program = Stream::new(Dictionary::new(), type1_program("dup 12 /fi put\ndup 65 /B put\n", &["fi", "B"]));
        let program = store.insert(Object::Stream(program));
        let descriptor = dict([(&b"FontFile"[..], Object::Reference(program))]);
        let mut font = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"Type1"))),
            (b"BaseFont", Object::Name(Name::from(b"ABCDEF+CMR12"))),
            (b"FontDescriptor", Object::Dictionary(descriptor)),
        ]);
        let text = |font: &Dictionary, value| {
            Font::load(&store, font).unwrap().unicode(Code { len: 1, value }).map(String::from)
        };
        assert_eq!(text(&font, 12).as_deref(), Some("\u{FB01}"));
        assert_eq!(text(&font, 65).as_deref(), Some("B"));
        // The program names no space, which the standard encoding gives.
        assert_eq!(text(&font, 32).as_deref(), Some(" "));
        // `/Encoding` goes before the program's own.
        font.insert(Name::from(b"Encoding"), Object::Name(Name::from(b"WinAnsiEncoding")));
        assert_eq!(text(&font, 65).as_deref(), Some("A"));
    }

    #[test]
    fn test_unicode_cmap_codes_say_themselves() {
        let store = Store::new(Limits::default());
        let font = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"Type0"))),
            (b"Encoding", Object::Name(Name::from(b"UniCNS-UTF16-H"))),
        ]);
        let font = Font::load(&store, &font).unwrap();
        assert_eq!(font.unicode(Code { len: 2, value: 0x4E2D }), Some("\u{4E2D}"));
        assert_eq!(font.unicode(Code { len: 4, value: 0xD840_DC89 }), Some("\u{20089}"));
        // Half a surrogate pair is no character.
        assert_eq!(font.unicode(Code { len: 2, value: 0xD840 }), None);
    }

    #[test]
    fn test_text_of_char_is_the_character_at_every_width_of_utf8() {
        for value in (0..=u32::from(char::MAX)).step_by(61).chain([0x7F, 0x80, 0x7FF, 0x800, 0xD7FF, 0xE000, 0xFFFF]) {
            if let Some(character) = char::from_u32(value) {
                assert_eq!(text_of_char(character), String::from(character));
            }
        }
    }

    #[cfg(feature = "cjk-cmaps")]
    #[test]
    fn test_cids_of_a_collection_say_its_characters() {
        let store = Store::new(Limits::default());
        let text = |encoding: &[u8], code| {
            let info = dict([(&b"Ordering"[..], Object::Name(Name::from(b"Japan1")))]);
            let descendant = dict([(&b"CIDSystemInfo"[..], Object::Dictionary(info))]);
            let font = dict([
                (&b"Subtype"[..], Object::Name(Name::from(b"Type0"))),
                (b"Encoding", Object::Name(Name::from(encoding))),
                (b"DescendantFonts", Object::Array(vec![Object::Dictionary(descendant)])),
            ]);
            Font::load(&store, &font).unwrap().unicode(code).map(String::from)
        };
        // The same kanji by its CID, and by its Shift-JIS code.
        assert_eq!(text(b"Identity-H", Code { len: 2, value: 1125 }).as_deref(), Some("\u{4E9C}"));
        assert_eq!(text(b"90ms-RKSJ-H", Code { len: 2, value: 0x889F }).as_deref(), Some("\u{4E9C}"));
    }

    #[test]
    fn test_type0_reads_two_byte_codes_and_cid_widths() {
        let store = Store::new(Limits::default());
        let widths = Object::Array(vec![
            Object::Integer(1),
            Object::Array(vec![Object::Integer(500), Object::Integer(600)]),
            Object::Integer(10),
            Object::Integer(20),
            Object::Integer(300),
        ]);
        let descendant = dict([(&b"W"[..], widths), (b"DW", Object::Integer(700))]);
        let font = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"Type0"))),
            (b"Encoding", Object::Name(Name::from(b"Identity-H"))),
            (b"DescendantFonts", Object::Array(vec![Object::Dictionary(descendant)])),
        ]);
        let font = Font::load(&store, &font).unwrap();
        let codes: Vec<Code> = font.codes(&[0, 1, 0, 2, 0, 15, 0, 3]).collect();
        assert_eq!(codes.iter().map(|code| code.value).collect::<Vec<_>>(), [1, 2, 15, 3]);
        let thousandths: Vec<f32> = codes.iter().map(|&code| (font.width(code) / WIDTH_SCALE).round()).collect();
        assert_eq!(thousandths, [500.0, 600.0, 300.0, 700.0]);
    }

    #[test]
    fn test_undescribed_font_with_an_unknown_name_is_times_roman() {
        // The style a name with no descriptor states is ignored: `m` is
        // 778 wide in Times-Roman and 889 in Helvetica-Bold.
        let store = Store::new(Limits::default());
        let width = |name: &[u8]| {
            let font = dict([
                (&b"Subtype"[..], Object::Name(Name::from(b"Type1"))),
                (b"BaseFont", Object::Name(Name::from(name))),
            ]);
            let font = Font::load(&store, &font).unwrap();
            let code = font.codes(b"m").next().unwrap();
            (font.width(code) / WIDTH_SCALE).round()
        };
        assert_eq!(width(b"ArialBold"), 778.0);
        assert_eq!(width(b"Arial,Bold"), 889.0);
    }

    /// A Type 0 font of the GB1 collection, not embedded, whose CMap is
    /// `encoding`, with `widths` as its `/W`.
    #[cfg(feature = "standard-fonts")]
    fn gb1_font(store: &Store, encoding: &[u8], widths: Vec<Object>) -> Font {
        let info = dict([
            (&b"Registry"[..], Object::Name(Name::from(b"Adobe"))),
            (b"Ordering", Object::Name(Name::from(b"GB1"))),
        ]);
        let descendant = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"CIDFontType0"))),
            (b"BaseFont", Object::Name(Name::from(b"STSong-Light"))),
            (b"CIDSystemInfo", Object::Dictionary(info)),
            (b"FontDescriptor", Object::Dictionary(dict([(&b"Flags"[..], Object::Integer(6))]))),
            (b"W", Object::Array(widths)),
        ]);
        let font = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"Type0"))),
            (b"Encoding", Object::Name(Name::from(encoding))),
            (b"DescendantFonts", Object::Array(vec![Object::Dictionary(descendant)])),
        ]);
        Font::load(store, &font).unwrap()
    }

    #[cfg(feature = "standard-fonts")]
    #[test]
    fn test_cjk_collection_font_draws_its_latin_glyphs_only() {
        let store = Store::new(Limits::default());
        let drawn = |encoding: &[u8], bytes: &[u8]| {
            let font = gb1_font(&store, encoding, Vec::new());
            font.codes(bytes).map(|code| font.outline(code).is_some()).collect::<Vec<_>>()
        };
        // `A`, then an ideograph the substitute lacks.
        assert_eq!(drawn(b"UniGB-UCS2-H", &[0, 0x41, 0x4E, 0]), [true, false]);
        // CID 34 is `A` in every collection.
        assert_eq!(drawn(b"Identity-H", &[0, 34]), [true]);
        // Any other CMap draws nothing: without the bundled CMaps it is not
        // known, so nothing is guessed; with them, it splits the bytes into
        // codes, but its ASCII lies in half-width CIDs the substitute lacks.
        let expected: &[bool] = if cfg!(feature = "cjk-cmaps") { &[false, false] } else { &[false] };
        assert_eq!(drawn(b"GBK-EUC-H", &[0, 0x41]), expected);
    }

    #[test]
    fn test_cid_to_gid_map_into_a_cid_keyed_cff_goes_through_its_charset() {
        // CID 1 maps to 7, which the program's charset holds as glyph 2.
        let glyphs = CidGlyphs::MapThroughCharset(MapThroughCharset {
            charset: HashMap::from([(0, 0), (7, 2)]),
            map: vec![0, 7],
        });
        assert_eq!(glyphs.glyph(1), Some(2));
        // A value the charset lacks draws nothing, rather than glyph 7.
        assert_eq!(
            CidGlyphs::MapThroughCharset(MapThroughCharset { charset: HashMap::new(), map: vec![0, 7] }).glyph(1),
            None
        );
    }

    #[cfg(feature = "standard-fonts")]
    #[test]
    fn test_cjk_collection_glyphs_keep_their_own_width() {
        // The CJK face's glyphs are drawn as they are, whatever `/W` says.
        let store = Store::new(Limits::default());
        let outline = |widths| {
            let font = gb1_font(&store, b"Identity-H", widths);
            let code = font.codes(&[0, 34]).next().unwrap();
            font.outline(code).unwrap()
        };
        let wide = vec![Object::Integer(34), Object::Array(vec![Object::Integer(2000)])];
        assert_eq!(outline(wide), outline(Vec::new()));
    }

    #[test]
    fn test_overlapping_cid_widths_are_found_by_binary_search() {
        // A `/W` whose ranges overlap: `32 [719] 0 180 719 181 [878] 182 65534 719`.
        // The search for 42 steps past `0 180`, behind `32`, so it takes
        // `/DW`; 26 lies before `32` and finds `0 180`.
        let store = Store::new(Limits::default());
        let numbers = |values: &[i64]| values.iter().map(|&value| Object::Integer(value)).collect::<Vec<_>>();
        let mut widths = numbers(&[32]);
        widths.push(Object::Array(numbers(&[719])));
        widths.extend(numbers(&[0, 180, 719, 181]));
        widths.push(Object::Array(numbers(&[878])));
        widths.extend(numbers(&[182, 65534, 719]));
        let descendant = dict([(&b"W"[..], Object::Array(widths))]);
        let font = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"Type0"))),
            (b"Encoding", Object::Name(Name::from(b"Identity-H"))),
            (b"DescendantFonts", Object::Array(vec![Object::Dictionary(descendant)])),
        ]);
        let font = Font::load(&store, &font).unwrap();
        let thousandths = |cid: u32| (font.width(Code { len: 2, value: cid }) / WIDTH_SCALE).round();
        assert_eq!([26, 32, 42, 181, 200].map(thousandths), [719.0, 719.0, 1000.0, 878.0, 719.0]);
    }

    /// A Type 0 Helvetica, not embedded, whose CIDs are Unicode values
    /// when `to_unicode`, and whose `A` is 1000 wide.
    #[cfg(feature = "standard-fonts")]
    fn unembedded_cid_font(to_unicode: bool) -> Font {
        use crate::internal::core::syntax::PdfString;

        let store = Store::new(Limits::default());
        let widths = Object::Array(vec![Object::Integer(0x41), Object::Array(vec![Object::Integer(1000)])]);
        let info = dict([
            (&b"Registry"[..], Object::String(PdfString::literal(&b"Adobe"[..]))),
            (b"Ordering", Object::String(PdfString::literal(&b"Identity"[..]))),
        ]);
        let descendant = dict([
            (&b"BaseFont"[..], Object::Name(Name::from(b"Helvetica"))),
            (b"CIDSystemInfo", Object::Dictionary(info)),
            (b"W", widths),
        ]);
        let mut font = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"Type0"))),
            (b"Encoding", Object::Name(Name::from(b"Identity-H"))),
            (b"DescendantFonts", Object::Array(vec![Object::Dictionary(descendant)])),
        ]);
        if to_unicode {
            font.insert(b"ToUnicode", Object::Name(Name::from(b"Identity-H")));
        }
        Font::load(&store, &font).unwrap()
    }

    #[cfg(feature = "standard-fonts")]
    #[test]
    fn test_simple_substitutes_stretch_unless_named_as_a_standard_font() {
        // Both draw with the bold serif; `A` is given twice its width.
        let a_width = |name: &[u8]| {
            let store = Store::new(Limits::default());
            let font = dict([
                (&b"Subtype"[..], Object::Name(Name::from(b"TrueType"))),
                (b"BaseFont", Object::Name(Name::from(name))),
                (b"FirstChar", Object::Integer(0x41)),
                (b"Widths", Object::Array(vec![Object::Integer(1444)])),
                (b"FontDescriptor", Object::Dictionary(dict([(&b"Flags"[..], Object::Integer(0))]))),
            ]);
            let outline = Font::load(&store, &font).unwrap().outline(Code { len: 1, value: 0x41 }).unwrap();
            outline.bounds(Transform::IDENTITY).map(|(low, high)| high.x - low.x).unwrap()
        };
        let (standard, other) = (a_width(b"TimesNewRoman,Bold"), a_width(b"TimesNewRomanX,Bold"));
        assert!((other / standard - 2.0).abs() < 1e-3, "{other} vs {standard}");
    }

    /// A source that gives Courier for every font, or nothing, and keeps
    /// what it was asked for.
    #[cfg(feature = "standard-fonts")]
    #[derive(Debug, Default)]
    struct CourierSource {
        asked: Mutex<Vec<(String, StandardFont)>>,
        gives: bool,
    }

    #[cfg(feature = "standard-fonts")]
    impl FontSource for CourierSource {
        fn font(&self, font: &MissingFont<'_>) -> Option<Bytes> {
            self.asked.lock().unwrap().push((font.name.to_owned(), font.standard));
            let courier = FontRequest {
                base_font: "Courier",
                flags: 0,
                italic_angle: 0.0,
                name: "Courier",
                name_says: NameSays::FamilyAndStyle,
                weight: None,
            };
            self.gives.then(|| Bytes::from_static(substitute(&courier).unwrap()))
        }
    }

    #[cfg(feature = "standard-fonts")]
    #[test]
    fn test_font_source_draws_a_missing_font_and_learns_its_standard_stand_in() {
        let outline = |source: Option<Arc<CourierSource>>| {
            let mut store = Store::new(Limits::default());
            if let Some(source) = source {
                store.set_font_source(source);
            }
            let font = dict([
                (&b"Subtype"[..], Object::Name(Name::from(b"TrueType"))),
                (b"BaseFont", Object::Name(Name::from(b"Arial,Bold"))),
                (b"FontDescriptor", Object::Dictionary(dict([(&b"Flags"[..], Object::Integer(0))]))),
            ]);
            Font::load(&store, &font).unwrap().outline(Code { len: 1, value: 0x41 }).unwrap()
        };
        let own = outline(None);
        let giving = Arc::new(CourierSource { gives: true, ..CourierSource::default() });
        assert_ne!(outline(Some(Arc::clone(&giving))).bounds(Transform::IDENTITY), own.bounds(Transform::IDENTITY));
        assert_eq!(*giving.asked.lock().unwrap(), [("Arial,Bold".to_owned(), StandardFont::HelveticaBold)]);
        // A source that gives nothing leaves pdfty's own substitute.
        let silent = Arc::new(CourierSource::default());
        assert_eq!(outline(Some(silent)).bounds(Transform::IDENTITY), own.bounds(Transform::IDENTITY));
    }

    #[cfg(feature = "standard-fonts")]
    #[test]
    fn test_unembedded_cid_font_draws_unicode_glyphs_stretched_to_their_widths() {
        let width = |path: &Path| path.bounds(Transform::IDENTITY).map(|(low, high)| high.x - low.x).unwrap();
        let code = Code { len: 2, value: 0x41 };
        let font = unembedded_cid_font(true);
        let drawn = font.outline(code).expect("a substitute A");
        let request = FontRequest {
            base_font: "Helvetica",
            flags: 0,
            italic_angle: 0.0,
            name: "Helvetica",
            name_says: NameSays::Style,
            weight: None,
        };
        let program = Program::Cff(Bytes::from_static(substitute(&request).unwrap()));
        let glyph = program.glyph_by_name("A").unwrap();
        let natural = program.outline(glyph).unwrap();
        let scale = 1.0 / program.advance(glyph).unwrap();
        assert!(
            (width(&drawn) / width(&natural) - scale).abs() < 1e-3,
            "{} vs {scale}",
            width(&drawn) / width(&natural)
        );
        // Without `/ToUnicode`, the CID is a place in the Mac glyph order,
        // where `A` is 36.
        // Unlisted in `/W`, it stretches to `/DW`, 1000 as well.
        let mac_a = unembedded_cid_font(false).outline(Code { len: 2, value: 36 }).expect("the Mac order's A");
        assert_eq!(mac_a.bounds(Transform::IDENTITY), drawn.bounds(Transform::IDENTITY));
    }

    #[test]
    fn test_w2_overrides_dw2_for_vertical_cid_fonts() {
        let store = Store::new(Limits::default());
        let w2 = Object::Array(vec![
            Object::Integer(10),
            Object::Array(vec![
                Object::Integer(-900),
                Object::Integer(450),
                Object::Integer(1100),
                Object::Integer(-800),
                Object::Integer(400),
                Object::Integer(1050),
            ]),
            Object::Integer(20),
            Object::Integer(25),
            Object::Integer(-1000),
            Object::Integer(500),
            Object::Integer(1300),
        ]);
        let descendant = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"CIDFontType2"))),
            (b"DW", Object::Integer(1000)),
            (b"DW2", Object::Array(vec![Object::Integer(880), Object::Integer(-1200)])),
            (b"W2", w2),
        ]);
        let font = dict([
            (&b"Subtype"[..], Object::Name(Name::from(b"Type0"))),
            (b"Encoding", Object::Name(Name::from(b"Identity-V"))),
            (b"DescendantFonts", Object::Array(vec![Object::Dictionary(descendant)])),
        ]);
        let font = Font::load(&store, &font).unwrap();
        let m10 = font.vertical_metrics(Code { len: 2, value: 10 }).unwrap();
        assert!(
            (m10.advance - (-0.9)).abs() < 1e-5
                && (m10.origin.x - 0.45).abs() < 1e-5
                && (m10.origin.y - 1.1).abs() < 1e-5
        );
        let m11 = font.vertical_metrics(Code { len: 2, value: 11 }).unwrap();
        assert!((m11.advance - (-0.8)).abs() < 1e-5 && (m11.origin.y - 1.05).abs() < 1e-5);
        let m22 = font.vertical_metrics(Code { len: 2, value: 22 }).unwrap();
        assert!((m22.advance - (-1.0)).abs() < 1e-5 && (m22.origin.y - 1.3).abs() < 1e-5);
        // Unlisted CID falls back to /DW2.
        let m99 = font.vertical_metrics(Code { len: 2, value: 99 }).unwrap();
        assert!((m99.advance - (-1.2)).abs() < 1e-5 && (m99.origin.y - 0.88).abs() < 1e-5);
    }
}
