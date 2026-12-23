//! The boxes of a JP2 file (ITU-T T.800, Annex I) that say what its
//! codestream's components are.

use super::super::work::{Failure, Fields};
use super::codestream;

// ========================================================================
// Constants
// ========================================================================

/// The length a box states when one of eight bytes follows its type, and
/// when it goes on to the end.
const LONG_BOX: u32 = 1;
const OPEN_BOX: u32 = 0;

/// The component a channel definition or a component mapping names when it
/// is about none.
const NO_COLOR: u16 = u16::MAX;

/// The most entries a palette has.
const MAX_ENTRIES: u16 = 1024;

/// The bits an entry is kept in, at most.
const MAX_ENTRY_DEPTH: u8 = 16;

// The numbers of the color spaces that are not plainly gray or RGB.
const CMYK: u32 = 12;
const YCCK: u32 = 13;
const LAB: u32 = 14;
const GRAY: u32 = 17;
const LUMA_CHROMA: u32 = 18;

// ========================================================================
// Data Structures
// ========================================================================

/// What a file says of its codestream.
#[derive(Default)]
pub(super) struct FileInfo<'a> {
    pub(super) channels: Vec<ChannelUse>,
    pub(super) codestream: &'a [u8],
    pub(super) color: Option<Color>,
    /// Whether there is only a codestream, without a file's boxes.
    pub(super) is_bare: bool,
    /// Which component, and column of the palette, each channel is.
    pub(super) mapping: Vec<Mapping>,
    pub(super) palette: Option<Palette>,
}

/// The color space a file states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Color {
    Cmyk,
    Gray,
    Lab(LabScale),
    /// Luma and chroma, to be made RGB.
    LumaChroma,
    Rgb,
    /// CMY as luma and chroma, and black.
    Ycck,
}

/// How the samples of a Lab image stand for its values: for each channel,
/// the range that all samples span and the sample that is zero. Without
/// them, the standard's own by the samples' depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LabScale(pub(super) Option<[(u32, u32); 3]>);

/// What one channel is for.
#[derive(Clone, Copy, Debug)]
pub(super) struct ChannelUse {
    pub(super) channel: u16,
    pub(super) role: Role,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    /// The color of this number, from 0.
    Color(u16),
    /// Opacity, of the whole image.
    Opacity,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Mapping {
    /// The palette's column, or `None` for the component as it is.
    pub(super) column: Option<u8>,
    pub(super) component: u16,
}

pub(super) struct Palette {
    /// The depth of each column.
    pub(super) depths: Vec<u8>,
    /// The entries, one after the other.
    pub(super) values: Vec<u16>,
}

// ========================================================================
// Reading
// ========================================================================

impl<'a> FileInfo<'a> {
    /// Reads the boxes of `data`, which may also be a bare codestream.
    pub(super) fn read(data: &'a [u8]) -> Result<Self, Failure> {
        let mut info = Self::default();
        if data.starts_with(&codestream::START[..2]) {
            info.codestream = data;
            info.is_bare = true;
            return Ok(info);
        }
        info.read_boxes(data);
        if info.codestream.is_empty() {
            // The boxes are damaged, but the codestream may not be.
            let start = codestream::START;
            let at = data.windows(start.len()).position(|bytes| bytes == start);
            info.codestream = &data[at.ok_or(Failure::Damaged("no codestream"))?..];
        }
        Ok(info)
    }

    /// Reads boxes up to one that is damaged.
    fn read_boxes(&mut self, data: &'a [u8]) {
        let mut fields = Fields(data);
        while let Ok((kind, body)) = split_box(&mut fields) {
            match &kind {
                b"jp2h" => self.read_boxes(body),
                b"jp2c" if self.codestream.is_empty() => self.codestream = body,
                b"colr" if self.color.is_none() => self.color = Color::read(Fields(body)),
                b"pclr" if self.palette.is_none() => self.palette = Palette::read(Fields(body)).ok(),
                b"cmap" if self.mapping.is_empty() => {
                    self.mapping = body.as_chunks().0.iter().copied().map(Mapping::read).collect();
                }
                b"cdef" if self.channels.is_empty() => {
                    let uses = body.get(2..).unwrap_or_default();
                    self.channels = uses.as_chunks().0.iter().copied().map(ChannelUse::read).collect();
                }
                _ => {}
            }
        }
    }
}

/// Takes the next box off `fields`: its type and what it holds.
fn split_box<'a>(fields: &mut Fields<'a>) -> Result<([u8; 4], &'a [u8]), Failure> {
    let len = fields.word()?;
    let kind = fields.array()?;
    let len = match len {
        OPEN_BOX => fields.0.len(),
        LONG_BOX => {
            let len = u64::from_be_bytes(fields.array()?);
            usize::try_from(len).unwrap_or(usize::MAX).saturating_sub(16)
        }
        len => (len as usize).checked_sub(8).ok_or(Failure::Damaged("a box of no length"))?,
    };
    Ok((kind, fields.take(len.min(fields.0.len()))?))
}

impl Color {
    /// The color space of a `colr` box, if it states one of use here. PDF
    /// has its own way to take in a color profile, so only what model it is
    /// for matters.
    fn read(mut fields: Fields<'_>) -> Option<Self> {
        let [method, _precedence, _approximation] = fields.array().ok()?;
        match method {
            1 => Some(match fields.word().ok()? {
                CMYK => Self::Cmyk,
                YCCK => Self::Ycck,
                LAB => Self::Lab(LabScale::read(fields)),
                GRAY => Self::Gray,
                LUMA_CHROMA => Self::LumaChroma,
                _ => Self::Rgb,
            }),
            2 => match fields.0.get(16..20)? {
                b"GRAY" => Some(Self::Gray),
                b"RGB " => Some(Self::Rgb),
                b"CMYK" => Some(Self::Cmyk),
                b"Lab " => Some(Self::Lab(LabScale(None))),
                _ => None,
            },
            _ => None,
        }
    }

    /// How many colors it has.
    pub(super) fn count(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::Lab(_) | Self::LumaChroma | Self::Rgb => 3,
            Self::Cmyk | Self::Ycck => 4,
        }
    }
}

impl LabScale {
    fn read(mut fields: Fields<'_>) -> Self {
        let mut pair = || Ok::<_, Failure>((fields.word()?, fields.word()?));
        let mut read = || Ok::<_, Failure>([pair()?, pair()?, pair()?]);
        Self(read().ok())
    }

    /// For each channel of `depth` bits, what a sample's share of the
    /// greatest is multiplied by, and what is then added.
    pub(super) fn terms(self, depth: u8) -> [(f32, f32); 3] {
        let whole = f32::powi(2.0, depth.into());
        let usual = [(100.0, 0.0), (170.0, whole / 2.0), (200.0, whole * 3.0 / 8.0)];
        let stated = self.0.map(|terms| terms.map(|(range, zero)| (range as f32, zero as f32)));
        stated.unwrap_or(usual).map(|(range, zero)| (range, -range * zero / (whole - 1.0)))
    }
}

impl ChannelUse {
    fn read(entry: [u8; 6]) -> Self {
        let half = |at: usize| u16::from_be_bytes([entry[at], entry[at + 1]]);
        let role = match (half(2), half(4)) {
            (_, NO_COLOR) => Role::Other,
            // A color channel for the whole image is the one of its place.
            (0, 0) => Role::Color(half(0)),
            (0, color) => Role::Color(color - 1),
            (1 | 2, 0) => Role::Opacity,
            (..) => Role::Other,
        };
        Self { channel: half(0), role }
    }
}

impl Mapping {
    fn read(entry: [u8; 4]) -> Self {
        Self { column: (entry[2] == 1).then_some(entry[3]), component: u16::from_be_bytes([entry[0], entry[1]]) }
    }
}

impl Palette {
    fn read(mut fields: Fields<'_>) -> Result<Self, Failure> {
        let count = fields.half()?;
        let columns = fields.byte()?;
        if !(1..=MAX_ENTRIES).contains(&count) || columns == 0 {
            return Err(Failure::Damaged("a bad palette"));
        }
        let depths: Vec<u8> = fields.take(columns.into())?.iter().map(|&depth| (depth & 0x7F) + 1).collect();
        if depths.iter().any(|&depth| depth > codestream::MAX_DEPTH) {
            return Err(Failure::Damaged("a bad palette"));
        }
        let mut values = Vec::with_capacity(usize::from(count) * depths.len());
        for _ in 0..count {
            for &depth in &depths {
                let bytes = fields.take(depth.div_ceil(8).into())?;
                let value = bytes.iter().fold(0_u64, |value, &byte| value << 8 | u64::from(byte));
                values.push((value >> depth.saturating_sub(MAX_ENTRY_DEPTH)) as u16);
            }
        }
        // Some writers state fewer bits than their entries take.
        let has_bits = |column: usize, depth: u8| {
            values.iter().skip(column).step_by(depths.len()).all(|&value| u32::from(value) < 1 << depth)
        };
        let depths = depths.iter().enumerate().map(|(column, &depth)| match depth.min(MAX_ENTRY_DEPTH) {
            depth if has_bits(column, depth) => depth,
            depth => depth.next_multiple_of(8),
        });
        Ok(Self { depths: depths.collect(), values })
    }
}
