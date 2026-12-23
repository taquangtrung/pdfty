//! JPEG 2000 decoding (ITU-T T.800): images coded as wavelets, in tiles,
//! with each resolution apart, so that a smaller image takes less work.
//!
//! Data that is damaged or cut short gives the image as far as it was
//! read.

mod blocks;
mod boxes;
mod codestream;
mod packets;
mod tile;
mod wavelet;

use super::work::{Failure, Work};
use boxes::{Color, FileInfo, Mapping, Role};
use codestream::{Area, Codestream, ComponentSize};
use tile::Plane;

// ========================================================================
// Constants
// ========================================================================

/// The chroma's weights in red, green and blue: how much of red-less-luma
/// red is, of both green is, and of blue-less-luma blue is.
const RED_BY_RED: f32 = 1.402;
const GREEN_BY_BLUE: f32 = 0.344_136;
const GREEN_BY_RED: f32 = 0.714_136;
const BLUE_BY_BLUE: f32 = 1.772;

/// The middle of 8-bit samples.
const MIDDLE: f32 = 128.0;

// ========================================================================
// Data Structures
// ========================================================================

/// What is wanted of an image.
#[derive(Clone, Copy, Debug)]
pub(super) struct Request {
    /// How many colors the image has, if it is known.
    pub(super) colors: Option<usize>,
    /// The most bytes the image may decode to.
    pub(super) max_size: u64,
    /// The least size to decode to, if less than the whole will do.
    pub(super) size: Option<[u32; 2]>,
    /// Whether to look the samples up in the file's palette.
    pub(super) uses_palette: bool,
}

/// A decoded image.
#[derive(Debug)]
pub(super) struct Image {
    /// Its opacity, a byte a pixel.
    pub(super) alpha: Option<Vec<u8>>,
    pub(super) colors: usize,
    /// Its colors by pixel, a byte each.
    pub(super) data: Vec<u8>,
    /// The bits each sample was coded in.
    pub(super) depth: u8,
    pub(super) height: u32,
    /// For a Lab image, what makes each channel's value of a sample's share
    /// of the greatest one: a factor, and a term added.
    pub(super) lab: Option<[(f32, f32); 3]>,
    pub(super) width: u32,
}

/// One channel, a sample a pixel.
struct Channel {
    depth: u8,
    samples: Vec<u16>,
}

/// Why an image is not decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Failed(Failure),
    /// It decodes to more than allowed.
    TooLarge,
}

impl From<Failure> for Refusal {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

// ========================================================================
// Decoding
// ========================================================================

/// Decodes `data`, a JP2 file or a bare codestream.
pub(super) fn decode(data: &[u8], request: Request, work: &mut Work<'_>) -> Result<Image, Refusal> {
    let info = FileInfo::read(data)?;
    let codestream = Codestream::read(info.codestream, work)?;
    let size = &codestream.size;
    // Two indices have no index between them, and samples of one bit no gray
    // between black and white.
    let is_indexed = info.palette.is_some() || !request.uses_palette;
    let is_bilevel = size.components.iter().any(|component| component.depth == 1);
    let dropped = if is_indexed || is_bilevel { 0 } else { dropped_levels(&codestream, request.size) };
    // Components that all have as few samples make a smaller image.
    let step = size.common_step();
    let image = size.image.map(|axis, at| at.div_ceil(step[axis])).halved(dropped);
    let (width, height) = (image.width(), image.height());
    let samples = u64::from(width) * u64::from(height) * size.components.len() as u64;
    if samples > request.max_size {
        return Err(Refusal::TooLarge);
    }
    let planes = tile::decode_planes(&codestream, dropped, work)?;
    let channels: Vec<Channel> = planes
        .into_iter()
        .zip(&size.components)
        .map(|(plane, component)| spread(plane, component, image, step))
        .collect();
    let channels = if request.uses_palette { look_up(channels, &info) } else { channels };
    let (color, alpha) = sort_channels(channels.len(), &info, request);
    let depth = color.first().map_or(8, |&channel| channels[channel].depth);
    let color: Vec<Vec<u8>> = color.iter().map(|&channel| channels[channel].to_bytes()).collect();
    let mut data = interleave(&color);
    match info.color {
        Some(Color::LumaChroma) if color.len() == 3 => {
            undo_luma_chroma(&mut data, 3);
        }
        // Nothing says so, but only chroma is ever coded in fewer samples.
        None if color.len() == 3 && request.colors.is_none() && size.has_sparse_chroma() => {
            undo_luma_chroma(&mut data, 3);
        }
        Some(Color::Ycck) if color.len() == 4 => {
            undo_luma_chroma(&mut data, 4);
            for pixel in data.as_chunks_mut::<4>().0 {
                for ink in &mut pixel[..3] {
                    *ink = !*ink;
                }
            }
        }
        Some(Color::Cmyk | Color::Gray | Color::Lab(_) | Color::LumaChroma | Color::Rgb | Color::Ycck) | None => {}
    }
    let alpha = alpha.map(|channel| channels[channel].to_bytes());
    let lab = match info.color {
        Some(Color::Lab(scale)) if color.len() == 3 => Some(scale.terms(depth)),
        Some(Color::Cmyk | Color::Gray | Color::Lab(_) | Color::LumaChroma | Color::Rgb | Color::Ycck) | None => None,
    };
    Ok(Image { alpha, colors: color.len(), data, depth, height, lab, width })
}

/// How many of the highest levels an image at least `wanted` in size can
/// do without.
fn dropped_levels(codestream: &Codestream<'_>, wanted: Option<[u32; 2]>) -> u32 {
    let Some([width, height]) = wanted else { return 0 };
    let step = codestream.size.common_step();
    let settings = codestream.tiles.iter().flat_map(|tile| &tile.settings.components);
    let levels = settings.map(|component| component.coding.levels).min().unwrap_or(0);
    let is_enough = |dropped: &u32| {
        let image = codestream.size.image.map(|axis, at| at.div_ceil(step[axis])).halved(*dropped);
        image.width() >= width && image.height() >= height
    };
    (1..=u32::from(levels)).take_while(is_enough).last().unwrap_or(0)
}

/// The samples of `plane` for each pixel of `image`, which lies `step`
/// times closer than the reference grid: a component with fewer samples
/// than pixels has each more than once.
fn spread(plane: Plane, component: &ComponentSize, image: Area, step: [u32; 2]) -> Channel {
    let depth = component.depth.min(tile::MAX_KEPT_DEPTH);
    if component.step == step {
        return Channel { depth, samples: plane.samples };
    }
    let places = |axis: usize, count: u32| -> Vec<usize> {
        let nearest = |at: u32| (at / component.step[axis]).saturating_sub(plane.start[axis]).min(count.max(1) - 1);
        (image.start[axis]..image.end[axis]).map(|at| nearest(at) as usize).collect()
    };
    let (columns, rows) = (places(0, plane.width), places(1, plane.height));
    let row_len = plane.width as usize;
    let mut samples = Vec::with_capacity(columns.len() * rows.len());
    for row in rows {
        let line = plane.samples.get(row * row_len..(row + 1) * row_len).unwrap_or_default();
        samples.extend(columns.iter().map(|&column| line.get(column).copied().unwrap_or(0)));
    }
    Channel { depth, samples }
}

/// The channels that the file's palette makes of the components.
fn look_up(channels: Vec<Channel>, info: &FileInfo<'_>) -> Vec<Channel> {
    let Some(palette) = &info.palette else { return channels };
    let columns = palette.depths.len();
    let last = palette.values.len() / columns - 1;
    // Without a mapping that makes sense, the first component goes through
    // each column. Some writers fill in only the mapping's first entry, and
    // so have a component go both through the palette and around it.
    let goes_through =
        |component: u16| info.mapping.iter().any(|mapping| mapping.component == component && mapping.column.is_some());
    let is_mapped = !info.mapping.is_empty()
        && info.mapping.iter().all(|mapping| {
            usize::from(mapping.component) < channels.len()
                && mapping.column.map_or(!goes_through(mapping.component), |column| usize::from(column) < columns)
        });
    let every_column = (0..).take(columns).map(|column| Mapping { column: Some(column), component: 0 });
    let mapping = if is_mapped { info.mapping.clone() } else { every_column.collect() };
    let mapped = mapping.iter().map(|mapping| {
        let component = &channels[usize::from(mapping.component)];
        let Some(column) = mapping.column.map(usize::from) else {
            return Channel { depth: component.depth, samples: component.samples.clone() };
        };
        let value = |&index: &u16| palette.values[usize::from(index).min(last) * columns + column];
        Channel { depth: palette.depths[column], samples: component.samples.iter().map(value).collect() }
    });
    mapped.collect()
}

/// Which of `count` channels are the image's colors, in order, and which is
/// its opacity.
fn sort_channels(count: usize, info: &FileInfo<'_>, request: Request) -> (Vec<usize>, Option<usize>) {
    let role = |channel: usize| {
        info.channels.iter().find(|entry| usize::from(entry.channel) == channel).map(|entry| entry.role)
    };
    let opacity = (0..count).find(|&channel| role(channel) == Some(Role::Opacity));
    let mut colors: Vec<(usize, usize)> = (0..count)
        .filter_map(|channel| match role(channel) {
            Some(Role::Color(color)) => Some((usize::from(color), channel)),
            Some(Role::Opacity | Role::Other) => None,
            None => Some((channel, channel)),
        })
        .collect();
    colors.sort_unstable();
    let mut colors: Vec<usize> = colors.into_iter().map(|(_, channel)| channel).collect();
    let wanted = request.colors.or(info.color.map(Color::count)).unwrap_or(match colors.len() {
        2 if info.is_bare => 1,
        4 if info.is_bare => 3,
        count => count,
    });
    // Without a word on it, the channel after the colors is the opacity.
    let is_unsaid = info.channels.is_empty() && colors.len() == wanted + 1;
    let opacity = opacity.or_else(|| if is_unsaid { colors.get(wanted).copied() } else { None });
    colors.truncate(wanted.max(1));
    (colors, opacity)
}

fn interleave(channels: &[Vec<u8>]) -> Vec<u8> {
    if let [only] = channels {
        return only.clone();
    }
    let len = channels.iter().map(Vec::len).min().unwrap_or(0);
    let mut data = vec![0; len * channels.len()];
    for (index, channel) in channels.iter().enumerate() {
        for (pixel, &sample) in data.chunks_exact_mut(channels.len()).zip(channel) {
            pixel[index] = sample;
        }
    }
    data
}

/// Makes the first three of each pixel's `count` samples RGB.
fn undo_luma_chroma(data: &mut [u8], count: usize) {
    for pixel in data.chunks_exact_mut(count) {
        let [luma, blue, red] = [pixel[0], pixel[1], pixel[2]].map(f32::from);
        let (blue, red) = (blue - MIDDLE, red - MIDDLE);
        let round = |value: f32| (value + 0.5) as u8;
        pixel[0] = round(luma + RED_BY_RED * red);
        pixel[1] = round(luma - GREEN_BY_BLUE * blue - GREEN_BY_RED * red);
        pixel[2] = round(luma + BLUE_BY_BLUE * blue);
    }
}

impl Channel {
    /// The samples scaled to 8 bits.
    fn to_bytes(&self) -> Vec<u8> {
        if self.depth == 8 {
            return self.samples.iter().map(|&sample| sample as u8).collect();
        }
        let max = (1_u32 << self.depth) - 1;
        self.samples.iter().map(|&sample| ((u32::from(sample) * 255 + max / 2) / max) as u8).collect()
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u32 = 20;
    const HEIGHT: u32 = 12;

    /// A lossless gray image of three resolutions, by OpenJPEG.
    const GRAY: &str = "\
        ff4fff5100290000000000140000000c0000000000000000000000140000000c00000000000000000001070101ff52000c00\
        000001000204040001ff5c000a4040484850484850ff90000a0000000000cf0001ff93df808806cd730c8b50cc1df6d2c657\
        b877d27fb7c7da211f688c7e0220142f82079186cbb35d9eba744f09cabf1293a3320f82eed667f4bce3ae6707c0df23b017\
        4343cd6bc1c4ad44ceda7c5806bfc7da3b3f0398fc04c0011b6d9ba5801e67f0fac777f29955961792d9e226abfc7bdf269c\
        819d1953566eb27ebf1a68403f1cf94d33066d336919c0f7c23614e6d2527fdeec12bd924939ac011bfcfdfc44aa7cdf110e\
        a4b37de59dd8d4678f22e3adfd5928dc5a4eeafc50b1cd27ff7fff7fffd9";

    fn gray() -> Vec<u8> {
        let digits = GRAY.as_bytes().as_chunks::<2>().0;
        digits.iter().map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect()
    }

    /// The samples `GRAY` was made of.
    fn gray_samples() -> Vec<u8> {
        (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| ((x * 13 + y * y * 7) % 256) as u8)).collect()
    }

    fn request() -> Request {
        Request { colors: None, max_size: 1 << 20, size: None, uses_palette: true }
    }

    fn make_box(kind: [u8; 4], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes(), &kind[..], body].concat()
    }

    /// A JP2 file of `GRAY` with a palette of three columns, the `n`th
    /// entry of which is `n`, 255 - `n` and 7, and with `cmap` as given.
    fn with_palette(cmap: &[u8]) -> Vec<u8> {
        let mut palette = vec![1, 0, 3, 7, 7, 7];
        palette.extend((0..=255).flat_map(|n| [n, 255 - n, 7]));
        let header = [
            make_box(*b"ihdr", &[0, 0, 0, HEIGHT as u8, 0, 0, 0, WIDTH as u8, 0, 1, 7, 7, 0, 0]),
            make_box(*b"colr", &[1, 0, 0, 0, 0, 0, 16]),
            make_box(*b"pclr", &palette),
            make_box(*b"cmap", cmap),
        ];
        [
            make_box(*b"jP  ", &[0x0D, 0x0A, 0x87, 0x0A]),
            make_box(*b"ftyp", b"jp2 \0\0\0\0jp2 "),
            make_box(*b"jp2h", &header.concat()),
            make_box(*b"jp2c", &gray()),
        ]
        .concat()
    }

    #[test]
    fn test_a_lossless_image_decodes_exactly() {
        let image = decode(&gray(), request(), &mut Work::unlimited()).unwrap();
        assert_eq!((image.width, image.height, image.colors, image.depth), (WIDTH, HEIGHT, 1, 8));
        assert_eq!(image.data, gray_samples());
    }

    #[test]
    fn test_only_samples_that_can_be_mixed_are_reduced() {
        let small = Request { size: Some([7, 4]), ..request() };
        let image = decode(&gray(), small, &mut Work::unlimited()).unwrap();
        assert_eq!((image.width, image.height), (10, 6));
        // Raw indices, for a color space that maps them itself.
        let indices = Request { size: Some([7, 4]), uses_palette: false, ..request() };
        assert_eq!(decode(&gray(), indices, &mut Work::unlimited()).unwrap().data, gray_samples());
    }

    #[test]
    fn test_a_garbled_component_mapping_uses_the_whole_palette() {
        let expected: Vec<u8> = gray_samples().iter().flat_map(|&n| [n, 255 - n, 7]).collect();
        let sound = [0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2];
        // Its components are 1, 2 and 3 of an image that has only 0.
        let garbled = [0, 1, 1, 0, 0, 2, 1, 1, 0, 3, 1, 2];
        for cmap in [sound, garbled] {
            let image = decode(&with_palette(&cmap), request(), &mut Work::unlimited()).unwrap();
            assert_eq!((image.colors, &image.data), (3, &expected), "{cmap:?}");
        }
    }

    #[test]
    fn test_size_and_work_are_limited() {
        let max_size = u64::from(WIDTH * HEIGHT) - 1;
        let refusal = decode(&gray(), Request { max_size, ..request() }, &mut Work::unlimited()).err();
        assert_eq!(refusal, Some(Refusal::TooLarge));
        let refusal = decode(&gray(), request(), &mut Work::new(100, None)).err();
        assert_eq!(refusal, Some(Refusal::Failed(Failure::Exhausted)));
    }

    #[test]
    fn test_no_cut_or_changed_byte_panics() {
        for data in [gray(), with_palette(&[0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2])] {
            for at in 0..data.len() {
                let _ = decode(&data[..at], request(), &mut Work::new(1 << 20, None));
                for value in [0, 0x7F, 0xFF] {
                    let mut changed = data.clone();
                    changed[at] = value;
                    let _ = decode(&changed, request(), &mut Work::new(1 << 20, None));
                }
            }
        }
    }
}
