//! Image samples at any bit depth, and their conversion to RGBA.

use std::collections::{HashMap, VecDeque};
use std::ops::{AddAssign, Mul, Range};

use crate::internal::core::error::{Error, Result};
use crate::internal::core::error::{ImageError, SampleLayout};
use bytes::Bytes;
use foldhash::fast::RandomState;

use crate::internal::content::color::{ColorSpace, Plane, PlaneInks, press_profile};
use crate::internal::content::icc::ByteConversion;
use crate::internal::content::image::{AlphaImage, RgbaImage};

// ========================================================================
// Constants
// ========================================================================

const RGBA: usize = 4;
const RGB: usize = 3;
const OPAQUE: u8 = u8::MAX;
const BITS_PER_BYTE: usize = 8;
const SUPPORTED_DEPTHS: [u8; 5] = [1, 2, 4, 8, 16];
/// The depth samples of up to a byte average to, and the depth of wider
/// ones.
const NARROW_BITS: u8 = 8;
const WIDE_BITS: u8 = 16;
/// The most distinct pixels a costly color conversion remembers.
const MAX_CACHED_COLORS: usize = 1 << 16;
/// The bits a pixel's raw samples may take to be remembered by them.
const CACHE_KEY_BITS: usize = 64;
/// The most halvings an image is averaged down by: blocks of 256 by 256.
const MAX_REDUCTION_SHIFT: u32 = 8;
/// The pixels an averaged image keeps beyond its drawn size before the
/// rasterizer's own averaging takes over, to leave room for grid
/// fitting: a scan drawn at exactly half its resolution is decoded
/// whole.
pub(crate) const REDUCTION_SLACK: u32 = 2;

/// What a target pixel's weights add up to in [`AxisWeights::filtered`].
const FILTER_TOTAL: u32 = 1 << 16;

/// Half a pixel: where a pixel's center lies from its edge.
const HALF_PIXEL: f64 = 0.5;

/// The set bits in each pair of a byte, most significant pair first.
const PAIR_COUNTS: [[u8; 4]; 256] = {
    let mut table = [[0_u8; 4]; 256];
    let mut bits = 0_u8;
    loop {
        let mut pair = 0;
        while pair < 4 {
            let pair_bits = (bits >> (6 - 2 * pair)) & 0b11;
            table[bits as usize][pair] = (pair_bits & 1) + ((pair_bits >> 1) & 1);
            pair += 1;
        }
        if bits == u8::MAX {
            break;
        }
        bits += 1;
    }
    table
};

// ========================================================================
// Data Structures
// ========================================================================

/// The decoded samples of an image, rows padded to whole bytes.
#[derive(Clone, Debug)]
pub(crate) struct Samples {
    /// An alpha channel the codec decoded with the image, one byte a pixel.
    pub(crate) alpha: Option<Bytes>,
    pub(crate) bits: u8,
    pub(crate) components: usize,
    data: Bytes,
    pub(crate) height: u32,
    row_len: usize,
    pub(crate) width: u32,
}

/// How a side of `source` pixels shrinks to fewer: for each target pixel,
/// the source pixels it takes and how much of each, so that a target
/// pixel's weights add up to [`AxisWeights::total`].
#[derive(Debug)]
pub struct AxisWeights {
    /// One span a target pixel.
    pub spans: Vec<WeightSpan>,
    /// What each target pixel's weights add up to.
    pub total: u64,
    /// The weights the spans index.
    pub weights: Vec<u32>,
}

/// The source pixels one target pixel covers: from `first`, as many as
/// `weights` indexes in [`AxisWeights::weights`].
#[derive(Debug)]
pub struct WeightSpan {
    /// The first source pixel covered.
    pub first: usize,
    /// Where the pixel's weights are.
    pub weights: Range<usize>,
}

// ========================================================================
// Traits
// ========================================================================

/// An integer that sums samples times their weights: 32 bits wide where
/// the sums fit, which is faster, and 64 where they do not.
trait WeightedSum: AddAssign + Copy + Default + From<u32> + Into<u64> + Mul<Output = Self> {}

impl WeightedSum for u32 {}
impl WeightedSum for u64 {}

// ========================================================================
// AxisWeights
// ========================================================================

impl AxisWeights {
    /// The weights of a side of `source` pixels shown across `target`, each
    /// the area of a source pixel a target pixel covers, in units of one
    /// over the target's count of a source pixel: they add up to `source`.
    #[must_use]
    pub fn new(source: u32, target: u32) -> Self {
        let (source, target) = (u64::from(source), u64::from(target.max(1)));
        let mut spans = Vec::with_capacity(usize::try_from(target).unwrap_or(0));
        let mut weights = Vec::new();
        for pixel in 0..target {
            // The target pixel spans [low, high), and source pixel `i`
            // [i * target, (i + 1) * target).
            let (low, high) = (pixel * source, (pixel + 1) * source);
            let (first, end) = (low / target, high.div_ceil(target).min(source));
            let start = weights.len();
            #[expect(clippy::cast_possible_truncation, reason = "at most the target side, a u32")]
            weights.extend((first..end).map(|i| (high.min((i + 1) * target) - low.max(i * target)) as u32));
            #[expect(clippy::cast_possible_truncation, reason = "within the source side")]
            spans.push(WeightSpan { first: first as usize, weights: start..weights.len() });
        }
        Self { spans, total: source, weights }
    }

    /// The weights the scaler gives a side of `source` pixels shown
    /// across fewer `target`: a smoothstep, `1 - 3x² + 2x³`, of each source
    /// pixel's distance from the target pixel's center, where `x` is that
    /// distance in target pixels and reaches one target pixel. Each target
    /// pixel's weights add up to [`AxisWeights::total`], 65,536. A side that does not
    /// shrink keeps its area weights.
    #[must_use]
    pub fn filtered(source: u32, target: u32) -> Self {
        let target = target.max(1);
        if target >= source {
            return Self::new(source, target);
        }
        let scale = f64::from(target) / f64::from(source);
        let reach = scale.recip();
        let mut spans = Vec::with_capacity(target as usize);
        let mut weights = Vec::new();
        let mut taps = Vec::new();
        for pixel in 0..target {
            let center = (f64::from(pixel) + HALF_PIXEL) * reach;
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to the source side")]
            let (first, end) = (
                (center - reach - HALF_PIXEL).floor().max(0.0) as u32,
                ((center + reach + HALF_PIXEL).ceil() as u32).min(source),
            );
            taps.clear();
            taps.extend((first..end).map(|index| {
                let x = ((f64::from(index) + HALF_PIXEL - center).abs() * scale).min(1.0);
                (2.0 * x - 3.0).mul_add(x * x, 1.0)
            }));
            let sum: f64 = taps.iter().sum();
            let start = weights.len();
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a share of FILTER_TOTAL")]
            weights.extend(taps.iter().map(|tap| (tap / sum * f64::from(FILTER_TOTAL)).round() as u32));
            // Rounding leaves the weights a little off their total: the
            // heaviest takes the difference.
            let pixel_weights = &mut weights[start..];
            let given: u32 = pixel_weights.iter().sum();
            if let Some(heaviest) = pixel_weights.iter_mut().max() {
                *heaviest = (*heaviest + FILTER_TOTAL).saturating_sub(given);
            }
            spans.push(WeightSpan { first: first as usize, weights: start..weights.len() });
        }
        Self { spans, total: u64::from(FILTER_TOTAL), weights }
    }
}

// ========================================================================
// Samples
// ========================================================================

impl Samples {
    /// Samples over `data`. Data shorter than the image is padded with
    /// zeros, as viewers draw a cut-off image.
    pub(crate) fn new(data: Bytes, width: u32, height: u32, components: usize, bits: u8) -> Result<Self> {
        if !SUPPORTED_DEPTHS.contains(&bits) || components == 0 {
            return Err(Error::Image(ImageError::Samples(SampleLayout { bits, components })));
        }
        // A codec may give a size of its own.
        if width == 0 || height == 0 {
            return Err(Error::Image(ImageError::NoSize));
        }
        let row_bits =
            usize::try_from(width).unwrap_or(usize::MAX).saturating_mul(components).saturating_mul(usize::from(bits));
        let row_len = row_bits.div_ceil(BITS_PER_BYTE);
        let needed = row_len.saturating_mul(usize::try_from(height).unwrap_or(usize::MAX));
        let data = if data.len() >= needed {
            data
        } else {
            let mut padded = data.to_vec();
            padded.resize(needed, 0);
            Bytes::from(padded)
        };
        Ok(Self { alpha: None, bits, components, data, height, row_len, width })
    }

    pub(crate) fn pixel_count(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// The samples widened to bytes as JPEG 2000 ones widen: each
    /// raw value shifted up, so that a 1-bit sample of 1 reads as 128, not
    /// 255. Samples of a byte or more are kept.
    pub(crate) fn shifted_to_bytes(self) -> Result<Self> {
        if self.bits >= NARROW_BITS {
            return Ok(self);
        }
        let shift = NARROW_BITS - self.bits;
        let mut data = Vec::with_capacity(self.pixel_count() * self.components);
        for y in 0..self.height {
            for x in 0..self.width {
                #[expect(clippy::cast_possible_truncation, reason = "values under a byte, shifted within one")]
                data.extend((0..self.components).map(|component| (self.get(x, y, component) as u8) << shift));
            }
        }
        let mut widened = Self::new(Bytes::from(data), self.width, self.height, self.components, NARROW_BITS)?;
        widened.alpha = self.alpha;
        Ok(widened)
    }

    /// The raw value of `component` of the pixel at (`x`, `y`).
    pub(crate) fn get(&self, x: u32, y: u32, component: usize) -> u16 {
        self.in_row(&self.data[y as usize * self.row_len..], x as usize, component)
    }

    /// The raw value of `component` of pixel `x` of `row`.
    fn in_row(&self, row: &[u8], x: usize, component: usize) -> u16 {
        let index = x * self.components + component;
        match self.bits {
            8 => u16::from(row[index]),
            16 => u16::from_be_bytes([row[index * 2], row[index * 2 + 1]]),
            bits => {
                let bit = index * usize::from(bits);
                let byte = row[bit / BITS_PER_BYTE];
                let shift = BITS_PER_BYTE - usize::from(bits) - bit % BITS_PER_BYTE;
                u16::from((byte >> shift) & ((1u8 << bits) - 1))
            }
        }
    }

    /// The components of the pixel at (`x`, `y`), each raw value mapped
    /// onto its `/Decode` range; a space of more components than the image
    /// repeats the last.
    fn read_components(&self, x: u32, y: u32, ranges: &[(f32, f32)], out: &mut [f32]) {
        let max = self.max_value();
        for (component, ((low, high), out)) in ranges.iter().zip(out).enumerate() {
            let raw = f32::from(self.get(x, y, component.min(self.components - 1)));
            *out = low + raw * (high - low) / max;
        }
    }

    fn max_value(&self) -> f32 {
        f32::from(u16::MAX >> (16 - self.bits))
    }

    /// The image in `space`, with `decode` mapping raw values to component
    /// values; every pixel opaque unless the codec gave an alpha channel.
    /// A `size` the image shows at lets a large image, without an alpha
    /// channel, shrink to it as it is drawn: see [`Self::reduced`]. A
    /// large scan never exists at full size in RGBA.
    /// Drawn on a `plane`, the colors are as [`ColorSpace::to_drawn`]
    /// gives them.
    pub(crate) fn to_rgba(
        &self,
        space: &ColorSpace,
        decode: Option<&[f32]>,
        size: Option<[u32; 2]>,
        plane: Option<Plane>,
    ) -> RgbaImage {
        let indexed = matches!(space, ColorSpace::Indexed(_));
        // Where averaging colors and averaging samples differ, as where
        // CMYK's black clamps, the samples are only halved: the colors
        // shrink the rest of the way, as the scaler shrinks them.
        let linear = averages_linearly(space, plane);
        let reduced = if linear { self.reduced(size, indexed) } else { self.halved(size, indexed) };
        let samples = reduced.as_ref().unwrap_or(self);
        let mut converter = samples.converter(space, decode, plane);
        let mut data = vec![OPAQUE; samples.pixel_count() * RGBA];
        for (y, row) in (0..samples.height).zip(data.chunks_exact_mut(samples.width as usize * RGBA)) {
            samples.convert_row(y, space, plane, &mut converter, row.as_chunks_mut::<RGBA>().0);
        }
        if let Some(alpha) = &samples.alpha {
            for (pixel, &alpha) in data.as_chunks_mut::<RGBA>().0.iter_mut().zip(alpha.iter()) {
                pixel[3] = alpha;
            }
        }
        let image = RgbaImage {
            data,
            has_alpha: samples.alpha.is_some(),
            height: samples.height,
            interpolate: false,
            mask_alpha: false,
            width: samples.width,
        };
        match size.filter(|_| !linear && !indexed && !image.has_alpha) {
            Some(size) => shrunk_colors(image, size),
            None => image,
        }
    }

    /// The first component as alpha, one byte a pixel, `decode` mapping
    /// raw values onto 0 to 1; shrunk for `size` as [`Self::to_rgba`]
    /// shrinks an image, so a mask stays over its image's pixels.
    pub(crate) fn to_alpha(&self, decode: Option<&[f32]>, size: Option<[u32; 2]>) -> AlphaImage {
        let reduced = self.reduced(size, false);
        let samples = reduced.as_ref().unwrap_or(self);
        let (low, high) = match decode {
            Some(&[low, high, ..]) => (low, high),
            Some(_) | None => (0.0, 1.0),
        };
        let max = samples.max_value();
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to a byte")]
        let table: Vec<u8> = (0..=u16::MAX >> (16 - samples.bits))
            .map(|raw| ((low + f32::from(raw) * (high - low) / max).clamp(0.0, 1.0) * f32::from(u8::MAX)).round() as u8)
            .collect();
        let mut data = Vec::with_capacity(samples.pixel_count());
        for y in 0..samples.height {
            if samples.bits == NARROW_BITS {
                let row = &samples.data[y as usize * samples.row_len..][..samples.row_len];
                data.extend(row.iter().step_by(samples.components).map(|&raw| table[usize::from(raw)]));
            } else {
                data.extend((0..samples.width).map(|x| table[usize::from(samples.get(x, y, 0))]));
            }
        }
        AlphaImage { data, height: samples.height, width: samples.width }
    }

    /// How this image shrinks to show at `size`.
    fn reduction(&self, [width, height]: [u32; 2], indexed: bool) -> Reduction {
        // The most halvings that leave at least `width` by `height`.
        let halvings = |width: u32, height: u32| {
            (0..MAX_REDUCTION_SHIFT)
                .take_while(|shift| self.width >> (shift + 1) >= width && self.height >> (shift + 1) >= height)
                .count()
        };
        let slack = [width, height].map(|side| side.saturating_add(REDUCTION_SLACK));
        #[expect(clippy::cast_possible_truncation, reason = "at most MAX_REDUCTION_SHIFT")]
        match halvings(slack[0], slack[1]) as u32 {
            0 => Reduction::Keep,
            _ if indexed => Reduction::Keep,
            average => Reduction::Average(average),
        }
    }

    /// The samples as drawn at `size`, the most pixels wide and
    /// tall the image shows: averaged over whole blocks while that leaves
    /// them a few pixels larger than shown, as it decodes them, and then
    /// over the pixels of `size` itself, so the rasterizer samples them one
    /// to one instead of averaging a full-size image. An Indexed image's
    /// indices cannot be averaged, and a codec's alpha channel is shrunk
    /// with its pixels by the rasterizer: neither is touched.
    fn reduced(&self, size: Option<[u32; 2]>, indexed: bool) -> Option<Samples> {
        let size = size.filter(|_| !indexed && self.alpha.is_none())?;
        match self.halved(Some(size), indexed) {
            Some(halved) => Some(halved.shrunk_to(size).unwrap_or(halved)),
            None => self.shrunk_to(size),
        }
    }

    /// The samples averaged over whole blocks while that leaves them a few
    /// pixels larger than `size`, the first step of [`Self::reduced`];
    /// `None` where no block fits, or the samples are not reduced.
    fn halved(&self, size: Option<[u32; 2]>, indexed: bool) -> Option<Samples> {
        let size = size.filter(|_| !indexed && self.alpha.is_none())?;
        let Reduction::Average(shift) = self.reduction(size, false) else { return None };
        let block = 1_u32 << shift;
        Some(self.shrunk([self.width.div_ceil(block), self.height.div_ceil(block)]))
    }

    /// The samples over the pixels of `size` where they are larger than it,
    /// as the scaler weighs them ([`AxisWeights::filtered`]); `None`
    /// when they fit already.
    fn shrunk_to(&self, [width, height]: [u32; 2]) -> Option<Samples> {
        let [width, height] = [width.max(1).min(self.width), height.max(1).min(self.height)];
        if (width, height) == (self.width, self.height) {
            return None;
        }
        let columns = AxisWeights::filtered(self.width, width);
        let rows = AxisWeights::filtered(self.height, height);
        Some(if self.bits == 1 && self.components == 1 {
            self.shrunk_bits_weighted(&columns, &rows)
        } else {
            self.shrunk_weighted(&columns, &rows)
        })
    }

    /// The samples averaged over the source pixels each pixel of an image
    /// `size` wide and tall covers, each side no larger than it is: over
    /// whole blocks where a side divides, and by the area each pixel
    /// covers where it does not. Samples of up to 8 bits average to 8 bits,
    /// scaled so each component's range is kept; 16 stay 16.
    fn shrunk(&self, [width, height]: [u32; 2]) -> Samples {
        let [width, height] = [width.min(self.width), height.min(self.height)];
        if width == 0 || height == 0 || (width, height) == (self.width, self.height) {
            return self.clone();
        }
        if self.bits == 1 && self.components == 1 {
            return match uniform_block(self.width, width) {
                Some(block) => self.shrunk_bits(block, width, height),
                None => self.shrunk_bits_by_area(width, height),
            };
        }
        self.shrunk_weighted(&AxisWeights::new(self.width, width), &AxisWeights::new(self.height, height))
    }

    /// A 1-bit image averaged over `block`-pixel columns, counting set bits
    /// a byte at a time, and over the rows each target row covers, by their
    /// area.
    fn shrunk_bits(&self, block: u32, width: u32, height: u32) -> Samples {
        let rows = AxisWeights::new(self.height, height);
        // Every source column weighs the target's width and every row its
        // area; all together they weigh the source's.
        let count = u64::from(self.width) * u64::from(self.height);
        let mut prefix = vec![0_u32; self.row_len + 1];
        let mut counts = vec![0_u64; width as usize];
        let mut sums = vec![0_u64; width as usize];
        let mut data = Vec::with_capacity(width as usize * height as usize);
        for span in &rows.spans {
            sums.fill(0);
            let lines = self.data[span.first * self.row_len..].chunks_exact(self.row_len);
            for (line, &row_weight) in lines.zip(&rows.weights[span.weights.clone()]) {
                counts.fill(0);
                add_bit_counts(line, block, &mut prefix, &mut counts);
                for (sum, &count) in sums.iter_mut().zip(&counts) {
                    *sum += count * u64::from(row_weight);
                }
            }
            data.extend(sums.iter().map(|&sum| average_byte(sum * u64::from(u8::MAX) * u64::from(width), count)));
        }
        Self {
            alpha: None,
            bits: NARROW_BITS,
            components: 1,
            data: Bytes::from(data),
            height,
            row_len: width as usize,
            width,
        }
    }

    /// A 1-bit image averaged by `columns` and `rows`, a pixel for each of
    /// their spans.
    fn shrunk_bits_weighted(&self, columns: &AxisWeights, rows: &AxisWeights) -> Samples {
        let (width, height) = (axis_len(columns), axis_len(rows));
        let count = columns.total * rows.total;
        let mut data = Vec::with_capacity(width as usize * height as usize);
        let mut unpacked = Vec::with_capacity(self.width as usize);
        let filter_line = |line: &[u8], sums: &mut [u32]| {
            unpacked.clear();
            unpacked.extend((0..self.width as usize).map(|x| bit_at(line, x)));
            for (sum, span) in sums.iter_mut().zip(&columns.spans) {
                let weights = &columns.weights[span.weights.clone()];
                *sum = unpacked[span.first..].iter().zip(weights).map(|(&bit, &weight)| bit * weight).sum();
            }
        };
        self.weigh_rows(rows, width as usize, filter_line, |sums| {
            data.extend(sums.iter().map(|&sum| average_byte(sum * u64::from(u8::MAX), count)));
        });
        Self {
            alpha: None,
            bits: NARROW_BITS,
            components: 1,
            data: Bytes::from(data),
            height,
            row_len: width as usize,
            width,
        }
    }

    /// Passes `emit` each target row's sums: the sums `filter_row` writes
    /// of each source row, `len` of them, weighted by `rows`. A source row
    /// is filtered once, however many target rows take it, and kept only
    /// while a later target row still may.
    fn weigh_rows<T: WeightedSum>(
        &self,
        rows: &AxisWeights,
        len: usize,
        mut filter_row: impl FnMut(&[u8], &mut [T]),
        mut emit: impl FnMut(&[u64]),
    ) {
        let mut kept: VecDeque<(usize, Vec<T>)> = VecDeque::new();
        let mut spare: Vec<Vec<T>> = Vec::new();
        let mut sums = vec![0_u64; len];
        for span in &rows.spans {
            // Spans start in order, so rows before this one are done with.
            while kept.front().is_some_and(|(row, _)| *row < span.first) {
                spare.extend(kept.pop_front().map(|(_, filtered)| filtered));
            }
            let end = span.first + span.weights.len();
            let mut next = kept.back().map_or(span.first, |(row, _)| row + 1);
            while next < end {
                let mut filtered = spare.pop().unwrap_or_else(|| vec![T::default(); len]);
                filter_row(&self.data[next * self.row_len..][..self.row_len], &mut filtered);
                kept.push_back((next, filtered));
                next += 1;
            }
            sums.fill(0);
            for ((_, filtered), &weight) in kept.iter().zip(&rows.weights[span.weights.clone()]) {
                let weight = u64::from(weight);
                for (sum, &value) in sums.iter_mut().zip(filtered) {
                    *sum += value.into() * weight;
                }
            }
            emit(&sums);
        }
    }

    /// A 1-bit image averaged over the source pixels each target pixel
    /// covers by their area, each span read from the running counts of a
    /// row's set bits, so that it costs the same wherever it falls.
    fn shrunk_bits_by_area(&self, width: u32, height: u32) -> Samples {
        let columns = AxisWeights::new(self.width, width);
        let rows = AxisWeights::new(self.height, height);
        let count = u64::from(self.width) * u64::from(self.height);
        // A source pixel wholly inside a target column weighs this much.
        let whole = u64::from(width);
        let mut prefix = vec![0_u32; self.row_len + 1];
        let mut sums = vec![0_u64; width as usize];
        let mut data = Vec::with_capacity(width as usize * height as usize);
        for span in &rows.spans {
            sums.fill(0);
            let lines = self.data[span.first * self.row_len..].chunks_exact(self.row_len);
            for (line, &row_weight) in lines.zip(&rows.weights[span.weights.clone()]) {
                count_bits_before(line, &mut prefix);
                for (sum, span) in sums.iter_mut().zip(&columns.spans) {
                    let weights = &columns.weights[span.weights.clone()];
                    let (first, last) = (span.first, span.first + weights.len() - 1);
                    let [opening, closing] = [weights[0], weights[weights.len() - 1]].map(u64::from);
                    // The first and last source pixel may be partly covered;
                    // the ones between weigh their whole share.
                    let mut area = whole * bits_in(line, &prefix, first, last + 1);
                    if opening != whole {
                        area -= (whole - opening) * u64::from(bit_at(line, first));
                    }
                    if last != first && closing != whole {
                        area -= (whole - closing) * u64::from(bit_at(line, last));
                    }
                    *sum += area * u64::from(row_weight);
                }
            }
            data.extend(sums.iter().map(|&sum| average_byte(sum * u64::from(u8::MAX), count)));
        }
        Self {
            alpha: None,
            bits: NARROW_BITS,
            components: 1,
            data: Bytes::from(data),
            height,
            row_len: width as usize,
            width,
        }
    }

    /// The samples averaged by `columns` and `rows`, a pixel for each of
    /// their spans: the average the rasterizer takes of an image it shrinks,
    /// taken here before the color is converted, so a conversion that is not
    /// linear sees averages.
    fn shrunk_weighted(&self, columns: &AxisWeights, rows: &AxisWeights) -> Samples {
        let (width, height) = (axis_len(columns), axis_len(rows));
        let count = columns.total * rows.total;
        let wide = self.bits == WIDE_BITS;
        // A raw value times `scale` is on the output's scale.
        let scale = if wide { 1 } else { u64::from(u8::MAX) / u64::from(u16::MAX >> (16 - self.bits)) };
        let components = self.components;
        let bits = if wide { WIDE_BITS } else { NARROW_BITS };
        let mut data =
            Vec::with_capacity(width as usize * height as usize * components * usize::from(bits) / BITS_PER_BYTE);
        let len = width as usize * components;
        let emit = |sums: &[u64]| {
            if wide {
                data.extend(sums.iter().flat_map(|&sum| average_word(sum, count).to_be_bytes()));
            } else if count.is_power_of_two() {
                // As `average_byte`, without a division: the scaler's
                // weights always come here.
                let (half, shift) = (count / 2, count.trailing_zeros());
                #[expect(clippy::cast_possible_truncation, reason = "an average of values that fit")]
                data.extend(sums.iter().map(|&sum| ((sum * scale + half) >> shift) as u8));
            } else {
                data.extend(sums.iter().map(|&sum| average_byte(sum * scale, count)));
            }
        };
        // A row's sums fit half as wide, but for the widest images.
        let most = columns.total.saturating_mul(u64::from(u16::MAX >> (16 - self.bits)));
        if u32::try_from(most).is_ok() {
            self.weigh_rows(rows, len, |row, sums: &mut [u32]| self.filter_row(columns, row, sums), emit);
        } else {
            self.weigh_rows(rows, len, |row, sums: &mut [u64]| self.filter_row(columns, row, sums), emit);
        }
        Self {
            alpha: None,
            bits,
            components,
            data: Bytes::from(data),
            height,
            row_len: width as usize * components * usize::from(bits) / BITS_PER_BYTE,
            width,
        }
    }

    /// Sums `row`'s samples, each times its column's weight, over each
    /// target column, into `sums`, which holds a target column's components.
    fn filter_row<T: WeightedSum>(&self, columns: &AxisWeights, row: &[u8], sums: &mut [T]) {
        let components = self.components;
        if self.bits == NARROW_BITS {
            match components {
                1 => return filter_bytes::<1, T>(columns, row, sums),
                3 => return filter_bytes::<3, T>(columns, row, sums),
                4 => return filter_bytes::<4, T>(columns, row, sums),
                _ => {}
            }
        }
        for (sums, span) in sums.chunks_exact_mut(components).zip(&columns.spans) {
            let weights = &columns.weights[span.weights.clone()];
            for (component, sum) in sums.iter_mut().enumerate() {
                *sum = T::default();
                for (x, &weight) in (span.first..).zip(weights) {
                    *sum += T::from(u32::from(self.in_row(row, x, component))) * T::from(weight);
                }
            }
        }
    }

    /// How this image's samples become RGB, fastest first.
    fn converter<'a>(&self, space: &'a ColorSpace, decode: Option<&[f32]>, plane: Option<Plane>) -> Converter<'a> {
        let plain = decode.is_none() && self.bits == 8 && self.components == space.components();
        let max = self.max_value();
        match space {
            ColorSpace::DeviceRgb if plain => {
                return plane.map_or(Converter::Rgb8, |plane| Converter::PlaneRgb8(plane.inks));
            }
            ColorSpace::Indexed(_) => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a sample value")]
                let table = (0..=max as u16)
                    .map(|raw| {
                        let index = match decode {
                            Some([low, high, ..]) => low + f32::from(raw) * (high - low) / max,
                            Some(_) | None => f32::from(raw),
                        };
                        rgb_bytes(space.to_drawn(&[index], plane))
                    })
                    .collect();
                return Converter::Table(table);
            }
            ColorSpace::DeviceCmyk
            | ColorSpace::DeviceGray
            | ColorSpace::DeviceRgb
            | ColorSpace::Icc(_)
            | ColorSpace::Lab(_)
            | ColorSpace::Pattern(_)
            | ColorSpace::Tinted(_) => {}
        }
        let count = space.components();
        let ranges: Vec<(f32, f32)> = (0..count)
            .map(|component| match decode {
                Some(decode) if decode.len() >= 2 * count => (decode[2 * component], decode[2 * component + 1]),
                Some(_) | None => default_range(space, component),
            })
            .collect();
        // One component at up to 8 bits has few values: convert each once.
        if count == 1 && self.bits <= 8 {
            let (low, high) = ranges[0];
            let table = (0..=u16::MAX >> (16 - self.bits))
                .map(|raw| rgb_bytes(space.to_drawn(&[low + f32::from(raw) * (high - low) / max], plane)))
                .collect();
            return Converter::Table(table);
        }
        let profile = match space {
            ColorSpace::DeviceCmyk => press_profile(),
            ColorSpace::Icc(profile) => Some(&**profile),
            ColorSpace::DeviceGray
            | ColorSpace::DeviceRgb
            | ColorSpace::Indexed(_)
            | ColorSpace::Lab(_)
            | ColorSpace::Pattern(_)
            | ColorSpace::Tinted(_) => None,
        };
        if let Some(profile) = profile
            && self.bits == NARROW_BITS
            && self.components == count
            && plane.is_none()
        {
            return Converter::Icc8(profile.for_bytes(&ranges));
        }
        // Through a profile, a function or Lab, each distinct pixel
        // converts once.
        let costly = profile.is_some() || matches!(space, ColorSpace::Lab(_) | ColorSpace::Tinted(_));
        let fits = self.components * usize::from(self.bits) <= CACHE_KEY_BITS;
        let cache = (costly && fits).then(HashMap::default);
        Converter::General(General { cache, ranges })
    }

    /// Converts row `y` into the color channels of `out`, one RGBA pixel
    /// each; alpha is left as it is.
    fn convert_row(
        &self,
        y: u32,
        space: &ColorSpace,
        plane: Option<Plane>,
        converter: &mut Converter<'_>,
        out: &mut [[u8; RGBA]],
    ) {
        let row = &self.data[y as usize * self.row_len..][..self.row_len];
        match converter {
            Converter::Icc8(conversion) => {
                let mut last: Option<(&[u8], [u8; 3])> = None;
                for (pixel, color) in out.iter_mut().zip(row.chunks_exact(self.components)) {
                    let rgb = match last {
                        Some((previous, rgb)) if previous == color => rgb,
                        Some(_) | None => rgb_bytes(conversion.to_rgb(color)),
                    };
                    pixel[..3].copy_from_slice(&rgb);
                    last = Some((color, rgb));
                }
            }
            Converter::PlaneRgb8(inks) => {
                // As `Plane::rgb`, in whole bytes.
                for (pixel, rgb) in out.iter_mut().zip(row.as_chunks::<3>().0) {
                    let most = rgb[0].max(rgb[1]).max(rgb[2]);
                    let on_plane = match inks {
                        PlaneInks::Black => [most; 3],
                        PlaneInks::Process => rgb.map(|value| value + (u8::MAX - most)),
                    };
                    pixel[..3].copy_from_slice(&on_plane);
                }
            }
            Converter::Rgb8 => {
                for (pixel, rgb) in out.iter_mut().zip(row.as_chunks::<3>().0) {
                    pixel[..3].copy_from_slice(rgb);
                }
            }
            Converter::Table(table) => {
                let bits = usize::from(self.bits);
                let stride = self.components * bits;
                let mask = (1_u16 << bits) - 1;
                for (x, pixel) in out.iter_mut().enumerate() {
                    let raw = if bits == 8 {
                        u16::from(row[x * self.components])
                    } else if bits == 16 {
                        let at = x * self.components * 2;
                        u16::from_be_bytes([row[at], row[at + 1]])
                    } else {
                        let bit = x * stride;
                        let shift = BITS_PER_BYTE - bits - bit % BITS_PER_BYTE;
                        (u16::from(row[bit / BITS_PER_BYTE]) >> shift) & mask
                    };
                    pixel[..3].copy_from_slice(&table.get(usize::from(raw)).copied().unwrap_or_default());
                }
            }
            Converter::General(General { cache: None, ranges }) => {
                let mut components = vec![0.0; ranges.len()];
                for (x, pixel) in (0..self.width).zip(out.iter_mut()) {
                    self.read_components(x, y, ranges, &mut components);
                    pixel[..3].copy_from_slice(&rgb_bytes(space.to_drawn(&components, plane)));
                }
            }
            Converter::General(General { cache: Some(cache), ranges }) => {
                let mut components = vec![0.0; ranges.len()];
                let mut last: Option<(u64, [u8; 3])> = None;
                for (x, pixel) in (0..self.width).zip(out.iter_mut()) {
                    // The raw samples, packed, name the pixel's color.
                    let key = (0..self.components)
                        .fold(0_u64, |key, component| key << self.bits | u64::from(self.get(x, y, component)));
                    let known = match last {
                        Some((previous, rgb)) if previous == key => Some(rgb),
                        Some(_) | None => cache.get(&key).copied(),
                    };
                    let rgb = known.unwrap_or_else(|| {
                        self.read_components(x, y, ranges, &mut components);
                        let rgb = rgb_bytes(space.to_drawn(&components, plane));
                        if cache.len() < MAX_CACHED_COLORS {
                            cache.insert(key, rgb);
                        }
                        rgb
                    });
                    pixel[..3].copy_from_slice(&rgb);
                    last = Some((key, rgb));
                }
            }
        }
    }
}

/// How an image shrinks to the size it shows at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reduction {
    /// Averaged by blocks this many halvings wide, when that leaves it a
    /// few pixels larger than shown; Indexed images are not averaged at
    /// all.
    Average(u32),
    Keep,
}

/// How samples become RGB.
enum Converter<'a> {
    /// Each pixel's components through the color space, after `/Decode`.
    General(General),
    /// 8-bit colors of a profile, `/Decode` applied.
    Icc8(ByteConversion<'a>),
    /// 8-bit RGB, without a `/Decode`, on the plane of these inks.
    PlaneRgb8(PlaneInks),
    /// 8-bit RGB, without a `/Decode`, copied.
    Rgb8,
    /// One component of at most 8 bits, or an Indexed sample: the color of
    /// each raw value.
    Table(Vec<[u8; 3]>),
}

/// Conversion through the color space, pixel by pixel.
struct General {
    /// The colors of pixels already converted, by their raw samples
    /// packed, when converting is costly and the samples fit a key.
    cache: Option<HashMap<u64, [u8; 3], RandomState>>,
    /// The `/Decode` range of each component.
    ranges: Vec<(f32, f32)>,
}

/// Sets `prefix[i]` to the set bits of a 1-bit `line` before byte `i`.
fn count_bits_before(line: &[u8], prefix: &mut [u32]) {
    prefix[0] = 0;
    for (byte, &bits) in line.iter().enumerate() {
        prefix[byte + 1] = prefix[byte] + bits.count_ones();
    }
}

/// How many of bits `from..to` of a 1-bit `line` are set, most significant
/// bit first, over [`count_bits_before`]'s counts of it.
fn bits_in(line: &[u8], prefix: &[u32], from: usize, to: usize) -> u64 {
    let (first, last) = (from / BITS_PER_BYTE, (to - 1) / BITS_PER_BYTE);
    let head = u8::MAX >> (from % BITS_PER_BYTE);
    let tail = u8::MAX << (BITS_PER_BYTE - 1 - (to - 1) % BITS_PER_BYTE);
    if first == last {
        return u64::from((line[first] & head & tail).count_ones());
    }
    let ends = (line[first] & head).count_ones() + (line[last] & tail).count_ones();
    u64::from(prefix[last] - prefix[first + 1]) + u64::from(ends)
}

/// Bit `x` of a 1-bit `line`, most significant bit first.
fn bit_at(line: &[u8], x: usize) -> u32 {
    u32::from((line[x / BITS_PER_BYTE] >> (BITS_PER_BYTE - 1 - x % BITS_PER_BYTE)) & 1)
}

/// Sums `row`'s pixels of `N` bytes, each times its column's weight, over
/// each target column, into `sums`.
fn filter_bytes<const N: usize, T: WeightedSum>(columns: &AxisWeights, row: &[u8], sums: &mut [T]) {
    let pixels = row.as_chunks::<N>().0;
    for (sums, span) in sums.as_chunks_mut::<N>().0.iter_mut().zip(&columns.spans) {
        let mut totals = [T::default(); N];
        for (pixel, &weight) in pixels[span.first..].iter().zip(&columns.weights[span.weights.clone()]) {
            for (total, &value) in totals.iter_mut().zip(pixel) {
                *total += T::from(u32::from(value)) * T::from(weight);
            }
        }
        *sums = totals;
    }
}

/// How many target pixels `weights` makes.
#[expect(clippy::cast_possible_truncation, reason = "one span a target pixel, of a u32 side")]
fn axis_len(weights: &AxisWeights) -> u32 {
    weights.spans.len() as u32
}

/// `value / divisor`, rounded half up: an average of values that fit a byte.
#[expect(clippy::cast_possible_truncation, reason = "an average of values that fit")]
fn average_byte(value: u64, divisor: u64) -> u8 {
    ((value + divisor / 2) / divisor) as u8
}

/// `value / divisor`, rounded half up: an average of values that fit two
/// bytes.
#[expect(clippy::cast_possible_truncation, reason = "an average of values that fit")]
fn average_word(value: u64, divisor: u64) -> u16 {
    ((value + divisor / 2) / divisor) as u16
}

/// The whole number of source pixels behind each of `target` pixels when
/// they divide exactly and the count is a power of two; `None` otherwise.
fn uniform_block(source: u32, target: u32) -> Option<u32> {
    let target = target.max(1);
    let block = source / target;
    (source.is_multiple_of(target) && block.is_power_of_two()).then_some(block)
}

/// Adds to `sums`, a count a target pixel, the set bits of a 1-bit `line`
/// under blocks of `block` source pixels, most significant bit first.
fn add_bit_counts(line: &[u8], block: u32, prefix: &mut [u32], sums: &mut [u64]) {
    match block {
        2 => {
            for (sums, &byte) in sums.chunks_mut(4).zip(line) {
                for (sum, &count) in sums.iter_mut().zip(&PAIR_COUNTS[usize::from(byte)]) {
                    *sum += u64::from(count);
                }
            }
        }
        4 => {
            for (sums, &byte) in sums.chunks_mut(2).zip(line) {
                let counts = PAIR_COUNTS[usize::from(byte)];
                sums[0] += u64::from(counts[0]) + u64::from(counts[1]);
                if let Some(second) = sums.get_mut(1) {
                    *second += u64::from(counts[2]) + u64::from(counts[3]);
                }
            }
        }
        8 => {
            for (sum, &byte) in sums.iter_mut().zip(line) {
                *sum += u64::from(byte.count_ones());
            }
        }
        1 => {
            for (sum, x) in sums.iter_mut().zip(0..) {
                *sum += u64::from(bit_at(line, x));
            }
        }
        _ => {
            count_bits_before(line, prefix);
            let block = block as usize;
            for (column, sum) in sums.iter_mut().enumerate() {
                *sum += bits_in(line, prefix, column * block, (column + 1) * block);
            }
        }
    }
}

/// Whether converting samples in `space`, drawn on `plane` if given, to
/// colors commutes with averaging them, so that samples may shrink before
/// they convert: gray always, and RGB unless it goes to CMYK. A profile
/// bends colors too little between neighbors to tell.
fn averages_linearly(space: &ColorSpace, plane: Option<Plane>) -> bool {
    match space {
        ColorSpace::DeviceGray => true,
        ColorSpace::DeviceRgb | ColorSpace::Icc(_) => plane.is_none(),
        ColorSpace::DeviceCmyk
        | ColorSpace::Indexed(_)
        | ColorSpace::Lab(_)
        | ColorSpace::Pattern(_)
        | ColorSpace::Tinted(_) => false,
    }
}

/// `image`, opaque, its colors shrunk to the pixels of `size` as the
/// scaler weighs them; as it is where it fits already.
fn shrunk_colors(image: RgbaImage, size: [u32; 2]) -> RgbaImage {
    let rgb: Vec<u8> =
        image.data.as_chunks::<RGBA>().0.iter().flat_map(|pixel| [pixel[0], pixel[1], pixel[2]]).collect();
    let shrunk = Samples::new(Bytes::from(rgb), image.width, image.height, RGB, NARROW_BITS)
        .ok()
        .and_then(|samples| samples.shrunk_to(size));
    match shrunk {
        Some(shrunk) => shrunk.to_rgba(&ColorSpace::DeviceRgb, None, None, None),
        None => image,
    }
}

/// The `/Decode` range a component has when the image gives none.
fn default_range(space: &ColorSpace, component: usize) -> (f32, f32) {
    match space {
        ColorSpace::Lab(lab) => match component {
            0 => (0.0, 100.0),
            1 => (lab.range[0], lab.range[1]),
            _ => (lab.range[2], lab.range[3]),
        },
        ColorSpace::DeviceCmyk
        | ColorSpace::DeviceGray
        | ColorSpace::DeviceRgb
        | ColorSpace::Icc(_)
        | ColorSpace::Indexed(_)
        | ColorSpace::Pattern(_)
        | ColorSpace::Tinted(_) => (0.0, 1.0),
    }
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a color channel in 0..=255")]
fn rgb_bytes(rgb: [f32; 3]) -> [u8; 3] {
    rgb.map(|value| (value.clamp(0.0, 1.0) * f32::from(u8::MAX)).round() as u8)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::content::color::Lab;

    #[test]
    fn test_packed_samples_read_msb_first() {
        // Two rows of three 2-bit gray pixels: 0 1 2, then 3 0 1; each row
        // is padded to a whole byte.
        let samples = Samples::new(Bytes::from_static(&[0b0001_1000, 0b1100_0100]), 3, 2, 1, 2).unwrap();
        let values: Vec<u16> =
            (0..2).flat_map(|y| (0..3).map(move |x| (x, y))).map(|(x, y)| samples.get(x, y, 0)).collect();
        assert_eq!(values, [0, 1, 2, 3, 0, 1]);
    }

    #[test]
    fn test_decode_array_inverts_gray() {
        let samples = Samples::new(Bytes::from_static(&[0, 255]), 2, 1, 1, 8).unwrap();
        let image = samples.to_rgba(&ColorSpace::DeviceGray, Some(&[1.0, 0.0]), None, None);
        assert_eq!(image.data, [255, 255, 255, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn test_reduced_size_averages_each_block() {
        // Rows of black and white columns, a gray left half of 64 and a
        // right half of 192, averaged two by two.
        const DATA: [u8; 16] = [0, 255, 0, 255, 0, 255, 0, 255, 64, 64, 192, 192, 64, 64, 192, 192];
        let samples = Samples::new(Bytes::from_static(&DATA), 4, 4, 1, 8).unwrap();
        let shrunk = samples.shrunk([2, 2]);
        assert_eq!((shrunk.width, shrunk.height), (2, 2));
        assert_eq!(shrunk.data[..], [128, 128, 64, 192]);
    }

    #[test]
    fn test_shifted_samples_reach_half_at_one_bit() {
        // A 1-bit row of 1 0 1: its ones widen to 128, not 255.
        let samples = Samples::new(Bytes::from_static(&[0b1010_0000]), 3, 1, 1, 1).unwrap();
        let widened = samples.shifted_to_bytes().unwrap();
        assert_eq!(widened.bits, 8);
        assert_eq!([0, 1, 2].map(|x| widened.get(x, 0, 0)), [128, 0, 128]);
    }

    /// `side` by `side` CMYK pixels alternating full cyan and black with
    /// white.
    fn cyan_and_white(side: u32) -> Samples {
        const INKED: [u8; 4] = [255, 0, 0, 255];
        const WHITE: [u8; 4] = [0; 4];
        let data: Vec<u8> = (0..side * side).flat_map(|index| if index % 2 == 0 { INKED } else { WHITE }).collect();
        Samples::new(Bytes::from(data), side, side, 4, 8).unwrap()
    }

    #[test]
    fn test_halving_averages_before_converting_color() {
        const HALF: f32 = 128.0 / 255.0;
        // Halved first, as a codec halves: half cyan with half black is
        // darker than half way from their color to white.
        let image = cyan_and_white(8).to_rgba(&ColorSpace::DeviceCmyk, None, Some([2, 2]), None);
        assert_eq!((image.width, image.height), (2, 2));
        let halved = rgb_bytes(ColorSpace::DeviceCmyk.to_rgb(&[HALF, 0.0, 0.0, HALF]));
        assert!(image.data.chunks(RGBA).all(|pixel| pixel[..3] == halved), "{:?}", image.data);
    }

    #[test]
    fn test_shrinking_converts_color_first() {
        // Shrunk by less than half, as the scaler shrinks: the converted
        // colors average, so black's clamp does not darken white.
        let samples = cyan_and_white(4);
        let image = samples.to_rgba(&ColorSpace::DeviceCmyk, None, Some([3, 3]), None);
        let full = samples.to_rgba(&ColorSpace::DeviceCmyk, None, None, None);
        let inks_first = samples.shrunk_to([3, 3]).unwrap().to_rgba(&ColorSpace::DeviceCmyk, None, None, None);
        assert_eq!((image.width, image.height), (3, 3));
        assert_eq!(image.data, shrunk_colors(full, [3, 3]).data);
        assert_ne!(image.data, inks_first.data);
    }

    #[test]
    fn test_one_bit_blocks_average_their_ones() {
        // Ten columns, so the last block crosses a byte: rows
        // 0b1111_0000_11 and 0b0011_1100_01, twice.
        const DATA: [u8; 8] =
            [0b1111_0000, 0b1100_0000, 0b0011_1100, 0b0100_0000, 0b1111_0000, 0b1100_0000, 0b0011_1100, 0b0100_0000];
        let samples = Samples::new(Bytes::from_static(&DATA), 10, 4, 1, 1).unwrap();
        // Blocks of two by two hold 2, 4, 2, 0 and 3 ones.
        assert_eq!(samples.shrunk([5, 2]).data[..], [128, 255, 128, 0, 191, 128, 255, 128, 0, 191]);
    }

    #[test]
    fn test_one_bit_shrink_weighs_unequal_blocks_by_area() {
        // One row of 1 1 0 0 1 shown across three pixels: the first covers
        // 1 and 1, the second a fifth of 1 and 0 and 0, the third two
        // fifths of 0 and all of 1; ones widen to 255.
        let samples = Samples::new(Bytes::from_static(&[0b1100_1000]), 5, 1, 1, 1).unwrap();
        assert_eq!(samples.shrunk([3, 1]).data[..], [255, 51, 153]);
    }

    #[test]
    fn test_rgb_bytes_on_a_plane_match_the_color_space() {
        let data: Vec<u8> = (0..60_u8).map(|i| i.wrapping_mul(89)).collect();
        let samples = Samples::new(Bytes::from(data.clone()), 20, 1, 3, 8).unwrap();
        for inks in [PlaneInks::Black, PlaneInks::Process] {
            let plane = Plane { inks, through_rgb: false };
            let image = samples.to_rgba(&ColorSpace::DeviceRgb, None, None, Some(plane));
            for (pixel, rgb) in image.data.as_chunks::<RGBA>().0.iter().zip(data.as_chunks::<3>().0) {
                let exact = rgb_bytes(plane.rgb(rgb.map(|value| f32::from(value) / f32::from(u8::MAX))));
                assert_eq!(pixel[..3], exact, "{rgb:?} {inks:?}");
            }
        }
    }

    #[test]
    fn test_samples_without_pixels_are_an_error() {
        for [width, height] in [[9, 0], [0, 9]] {
            let empty = Samples::new(Bytes::new(), width, height, 1, 1);
            assert!(matches!(empty, Err(Error::Image(ImageError::NoSize))));
        }
    }

    #[test]
    fn test_final_shrink_spreads_a_line_over_two_pixels() {
        // One set column, 20, of 64 shown across 32 pixels: the filter draws
        // it 19 in pixel 9 and 107 in pixel 10, where an area average
        // would put 128 in pixel 10 alone.
        let row = (0..8).map(|byte| if byte == 2 { 0b0000_1000 } else { 0 }).collect::<Vec<u8>>();
        let samples = Samples::new(Bytes::from(row), 64, 1, 1, 1).unwrap();
        let image = samples.to_rgba(&ColorSpace::DeviceGray, None, Some([32, 1]), None);
        let grays: Vec<u8> = image.data.chunks(RGBA).map(|pixel| pixel[0]).collect();
        for (pixel, expected) in [(8, 0), (9, 19), (10, 107), (11, 0)] {
            assert!(grays[pixel].abs_diff(expected) <= 1, "pixel {pixel}: {} for {expected}", grays[pixel]);
        }
    }

    #[test]
    fn test_one_bit_shrink_by_area_matches_each_bits_weight() {
        // A 1-bit image whose sides halve unevenly, shown across sizes that
        // divide by no power of two: the prefix-sum path must weigh each
        // bit as the per-bit path does.
        let mut bits = 0x1234_5678_9abc_u64;
        let mut data = Vec::new();
        for _ in 0..13 * 3 {
            for _ in 0..11 {
                data.push(u8::try_from(bits & 0xff).unwrap());
                bits = bits.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                bits ^= bits >> 33;
            }
        }
        let samples = Samples::new(Bytes::from(data), 87, 13, 1, 1).unwrap();
        for size in [[50, 7], [29, 13], [87, 5], [31, 9]] {
            let by_area = samples.shrunk_bits_by_area(size[0], size[1]);
            let weighted = samples.shrunk_weighted(&AxisWeights::new(87, size[0]), &AxisWeights::new(13, size[1]));
            assert_eq!(by_area.data, weighted.data, "{size:?}");
            // The filter weighs the bits as it weighs bytes.
            let (columns, rows) = (AxisWeights::filtered(87, size[0]), AxisWeights::filtered(13, size[1]));
            let bits = samples.shrunk_bits_weighted(&columns, &rows);
            assert_eq!(bits.data, samples.shrunk_weighted(&columns, &rows).data, "{size:?}");
        }
    }

    #[test]
    fn test_cmyk_bytes_match_the_color_space() {
        const DATA: [u8; 12] = [0, 0, 0, 128, 255, 0, 51, 0, 10, 200, 30, 90];
        let samples = Samples::new(Bytes::from_static(&DATA), 3, 1, 4, 8).unwrap();
        let fast = samples.to_rgba(&ColorSpace::DeviceCmyk, None, None, None);
        for (pixel, cmyk) in fast.data.chunks(RGBA).zip(DATA.chunks(4)) {
            let unit = cmyk.iter().map(|&value| f32::from(value) / 255.0).collect::<Vec<_>>();
            assert_eq!(&pixel[..3], rgb_bytes(ColorSpace::DeviceCmyk.to_rgb(&unit)), "{cmyk:?}");
        }
    }

    #[test]
    fn test_remembered_colors_match_each_pixel() {
        // Lab pixels where neighbors repeat, return after another color,
        // or differ in one component only: each must convert as it would
        // alone.
        const DATA: [u8; 18] = [50, 10, 200, 50, 10, 200, 50, 200, 10, 80, 10, 200, 50, 10, 200, 50, 10, 201];
        let space = ColorSpace::Lab(Lab { range: [-128.0, 127.0, -128.0, 127.0] });
        let samples = Samples::new(Bytes::from_static(&DATA), 6, 1, 3, 8).unwrap();
        let image = samples.to_rgba(&space, None, None, None);
        for (pixel, lab) in image.data.chunks(RGBA).zip(DATA.chunks(3)) {
            let ranges = (0..3).map(|component| default_range(&space, component));
            let lab: Vec<f32> =
                lab.iter().zip(ranges).map(|(&raw, (low, high))| low + f32::from(raw) * (high - low) / 255.0).collect();
            assert_eq!(&pixel[..3], rgb_bytes(space.to_rgb(&lab)), "{lab:?}");
        }
    }

    #[test]
    fn test_one_bit_shrink_by_four_handles_odd_target_width() {
        // 12 pixels wide shrunk by 4 to 3 (odd) leaves a trailing 1-element chunk.
        let samples = Samples::new(Bytes::from_static(&[0b1111_0000, 0b1010_0000]), 12, 1, 1, 1).unwrap();
        let shrunk = samples.shrunk([3, 1]);
        assert_eq!(shrunk.data.as_ref(), &[255, 0, 128]);
    }

    #[test]
    fn test_short_data_is_padded() {
        let samples = Samples::new(Bytes::from_static(&[9]), 2, 2, 1, 8).unwrap();
        assert_eq!(samples.get(1, 1, 0), 0);
    }
}
