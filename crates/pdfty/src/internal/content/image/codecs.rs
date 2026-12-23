//! The image codecs besides JPEG: JPEG 2000, JBIG2 and CCITT fax.
//!
//! Each has its decoder in a module of its own, enabled by the `codecs`
//! feature. Bilevel images come out as 1-bit
//! samples where 0 is black, as PDF's DeviceGray reads them; JPEG 2000 as
//! samples in the image's own components, 8-bit unless coded in 1, 2 or 4
//! bits, with its alpha channel kept apart.

use crate::internal::core::error::FilterFailure;
use crate::internal::core::error::{Error, Result};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::Dictionary;

use crate::internal::content::image::samples::Samples;

// ========================================================================
// Decoding
// ========================================================================

/// Decodes `data`, encoded with the image filter `filter` under `params`,
/// into samples of `[width, height]` as the image dictionary states. `components` is the color space's
/// count, if the image names one; `resolve_palette` expands a JPEG 2000
/// palette; `size` is the most pixels the image shows at, which lets
/// JPEG 2000 skip finer resolution levels.
#[cfg(feature = "codecs")]
#[expect(clippy::too_many_arguments, reason = "internal codec dispatch")]
pub(super) fn decode(
    store: &Store,
    filter: &[u8],
    params: &Dictionary,
    data: &[u8],
    [width, height]: [u32; 2],
    components: Option<usize>,
    resolve_palette: bool,
    size: Option<[u32; 2]>,
) -> Result<Samples> {
    match filter {
        b"CCITTFaxDecode" => enabled::ccitt(store, params, data, height),
        b"JBIG2Decode" => enabled::jbig2(store, params, data, [width, height]),
        b"JPXDecode" => enabled::jpx(store, data, components, resolve_palette, size),
        _ => Err(Error::filter(String::from_utf8_lossy(filter), FilterFailure::WrongStream)),
    }
}

/// Without the `codecs` feature, every image filter but JPEG is an error.
#[cfg(not(feature = "codecs"))]
#[expect(clippy::too_many_arguments, reason = "matches the codecs feature signature")]
pub(super) fn decode(
    _store: &Store,
    filter: &[u8],
    _params: &Dictionary,
    _data: &[u8],
    _sides: [u32; 2],
    _components: Option<usize>,
    _resolve_palette: bool,
    _size: Option<[u32; 2]>,
) -> Result<Samples> {
    Err(Error::filter(String::from_utf8_lossy(filter), FilterFailure::Unsupported))
}

#[cfg(feature = "codecs")]
mod enabled {
    use crate::internal::core::error::{Error, LimitExceeded, LimitKind, Result};
    use crate::internal::core::store::Store;
    use crate::internal::core::syntax::{Dictionary, Object};
    use bytes::Bytes;

    use crate::internal::content::color::{ColorSpace, Lab};
    use crate::internal::content::image::ccitt::{Coding, Fax};
    use crate::internal::content::image::jbig2;
    use crate::internal::content::image::jpx::{self, Refusal};
    use crate::internal::content::image::samples::{REDUCTION_SLACK, Samples};
    use crate::internal::content::image::work::{Failure, Work};
    use crate::internal::content::stream::decode_stream;

    /// A fax page's width when `/Columns` is missing.
    const DEFAULT_COLUMNS: u32 = 1728;

    const BITS_PER_BYTE: usize = 8;

    /// The work any JBIG2 image may take, however small it is: about a
    /// quarter of a second.
    const MIN_JBIG2_WORK: u64 = 1 << 26;

    /// The most work any JBIG2 image may take: a few seconds.
    const MAX_JBIG2_WORK: u64 = 1 << 31;

    /// The work each pixel of a JBIG2 image earns it. Scanned pages take
    /// one to three a pixel.
    const JBIG2_WORK_PER_PIXEL: u64 = 8;

    /// The most work a JPEG 2000 image may take: some ten seconds. A
    /// lossless scan of 100 megapixels takes a quarter of it.
    const MAX_JPX_WORK: u64 = 1 << 33;

    /// The values a* and b* have at most, for an image that states its own.
    const LAB_RANGE: [f32; 4] = [-128.0, 127.0, -128.0, 127.0];

    /// The JPEG 2000 depths whose samples are kept at their depth.
    const PACKED_DEPTHS: [u8; 3] = [1, 2, 4];

    /// Packs fax rows into 1-bit samples, white by default.
    pub(super) struct BitRows {
        /// The sample value of a black pixel: 0 unless `/BlackIs1`.
        black: bool,
        columns: u32,
        pub(super) data: Vec<u8>,
        rows: u32,
        stride: usize,
    }

    impl BitRows {
        pub(super) fn new(columns: u32, black: bool) -> Self {
            Self { black, columns, data: Vec::new(), rows: 0, stride: (columns as usize).div_ceil(BITS_PER_BYTE) }
        }

        pub(super) fn push_row(&mut self, changes: &[u32]) {
            let start = self.rows as usize * self.stride;
            let white = if self.black { 0x00 } else { 0xFF };
            self.data.resize(start + self.stride, white);
            let row = &mut self.data[start..];
            // `changes` alternate white to black and back, from white.
            let mut edges = changes.iter().map(|&edge| edge.min(self.columns) as usize);
            while let Some(from) = edges.next() {
                let to = edges.next().unwrap_or(self.columns as usize);
                flip_bits(row, from, to);
            }
            self.rows += 1;
        }
    }

    /// Flips bits `from..to` of `row`, most significant first: a byte at a
    /// time in the middle of the run.
    pub(super) fn flip_bits(row: &mut [u8], from: usize, to: usize) {
        if from >= to {
            return;
        }
        let (first, last) = (from / BITS_PER_BYTE, (to - 1) / BITS_PER_BYTE);
        let head = u8::MAX >> (from % BITS_PER_BYTE);
        let tail = u8::MAX << (BITS_PER_BYTE - 1 - (to - 1) % BITS_PER_BYTE);
        if first == last {
            row[first] ^= head & tail;
            return;
        }
        row[first] ^= head;
        for byte in &mut row[first + 1..last] {
            *byte = !*byte;
        }
        row[last] ^= tail;
    }

    pub(super) fn ccitt(store: &Store, params: &Dictionary, data: &[u8], height: u32) -> Result<Samples> {
        let integer = |key: &[u8]| params.get(key).and_then(|value| value.as_integer().ok());
        let flag = |key: &[u8], default: bool| match params.get(key) {
            Some(Object::Boolean(value)) => *value,
            Some(_) | None => default,
        };
        let k = integer(b"K").unwrap_or(0);
        let columns = integer(b"Columns").and_then(|columns| u32::try_from(columns).ok()).unwrap_or(DEFAULT_COLUMNS);
        check_bilevel_size(store, columns, height)?;
        let fax = Fax {
            coding: match k {
                ..0 => Coding::Group4,
                0 => Coding::Group3OneD,
                1.. => Coding::Group3TwoD,
            },
            columns,
            rows: height,
            rows_on_bytes: flag(b"EncodedByteAlign", false),
        };
        let mut rows = BitRows::new(columns, flag(b"BlackIs1", false));
        fax.decode(data, |changes| rows.push_row(changes));
        // A damaged fax keeps the rows read before the damage.
        if rows.rows == 0 {
            return Err(Error::corrupt("CCITTFaxDecode", "no rows"));
        }
        Samples::new(Bytes::from(rows.data), columns, height, 1, 1)
    }

    /// Decodes a JBIG2 image of `[width, height]`, as its dictionary states:
    /// its size, not the stream's, sets the work it may take.
    pub(super) fn jbig2(store: &Store, params: &Dictionary, data: &[u8], [width, height]: [u32; 2]) -> Result<Samples> {
        check_bilevel_size(store, width, height)?;
        let globals = match params.get(b"JBIG2Globals") {
            Some(globals) => match &*store.resolve(globals)? {
                Object::Stream(stream) => Some(decode_stream(store, stream)?),
                Object::Array(_)
                | Object::Boolean(_)
                | Object::Dictionary(_)
                | Object::Integer(_)
                | Object::Name(_)
                | Object::Null
                | Object::Real(_)
                | Object::Reference(_)
                | Object::String(_) => None,
            },
            None => None,
        };
        let earned = (u64::from(width) * u64::from(height)).saturating_mul(JBIG2_WORK_PER_PIXEL);
        let cancel = store.limits().cancel.as_deref();
        let mut work = Work::new(earned.clamp(MIN_JBIG2_WORK, MAX_JBIG2_WORK), cancel);
        let bitmap = jbig2::decode(data, globals.as_deref(), &mut work)
            .map_err(|failure| failure_error("JBIG2Decode", failure))?;
        // JBIG2 marks black with 1; PDF's gray reads 0 as black.
        let mut packed = bitmap.to_bytes();
        for byte in &mut packed {
            *byte = !*byte;
        }
        Samples::new(Bytes::from(packed), bitmap.width, bitmap.height, 1, 1)
    }

    /// Refuses an image of one bit a pixel that decodes to more than the
    /// limit.
    fn check_bilevel_size(store: &Store, width: u32, height: u32) -> Result<()> {
        let limit = store.limits().max_decoded_size;
        if u64::from(width.div_ceil(u8::BITS)) * u64::from(height) > limit {
            return Err(Error::Limit(LimitExceeded { kind: LimitKind::ImageSize, limit }));
        }
        Ok(())
    }

    /// Rows of 8-bit samples scaled down to `depth` bits and packed, most
    /// significant first, each row starting on a byte.
    pub(super) fn pack(samples: &[u8], per_row: usize, depth: u8) -> Vec<u8> {
        let max = (1_u16 << depth) - 1;
        let row_bytes = (per_row * usize::from(depth)).div_ceil(BITS_PER_BYTE);
        let mut out = Vec::with_capacity(samples.len().div_ceil(per_row.max(1)) * row_bytes);
        for row in samples.chunks(per_row.max(1)) {
            let start = out.len();
            out.resize(start + row_bytes, 0);
            for (index, &sample) in row.iter().enumerate() {
                let level = (u16::from(sample) * max + u16::from(u8::MAX) / 2) / u16::from(u8::MAX);
                let bit = index * usize::from(depth);
                let shift = BITS_PER_BYTE - usize::from(depth) - bit % BITS_PER_BYTE;
                #[expect(clippy::cast_possible_truncation, reason = "a level of at most 4 bits")]
                let level = level as u8;
                out[start + bit / BITS_PER_BYTE] |= level << shift;
            }
        }
        out
    }

    pub(super) fn jpx(
        store: &Store,
        data: &[u8],
        components: Option<usize>,
        resolve_palette: bool,
        size: Option<[u32; 2]>,
    ) -> Result<Samples> {
        let limit = store.limits().max_decoded_size;
        let request = jpx::Request {
            colors: components,
            max_size: limit,
            // The decoder may skip resolution levels finer than shown.
            size: size.map(|size| size.map(|side| side.saturating_add(REDUCTION_SLACK))),
            // An Indexed color space in the PDF maps the raw indices itself;
            // every other space (or none) reads the palette's colors.
            uses_palette: resolve_palette,
        };
        let mut work = Work::new(MAX_JPX_WORK, store.limits().cancel.as_deref());
        let image = jpx::decode(data, request, &mut work).map_err(|refusal| match refusal {
            Refusal::Failed(failure) => failure_error("JPXDecode", failure),
            Refusal::TooLarge => Error::Limit(LimitExceeded { kind: LimitKind::ImageSize, limit }),
        })?;
        let jpx::Image { alpha, colors, mut data, depth, height, lab, width } = image;
        if let Some(terms) = lab {
            lab_to_rgb(&mut data, terms);
        }
        // Samples of a few bits keep their depth, as an Indexed image reads
        // them as indices.
        let (data, bits) = if alpha.is_none() && PACKED_DEPTHS.contains(&depth) {
            (pack(&data, (width as usize).saturating_mul(colors), depth), depth)
        } else {
            (data, 8)
        };
        let mut samples = Samples::new(Bytes::from(data), width, height, colors, bits)?;
        samples.alpha = alpha.map(Bytes::from);
        Ok(samples)
    }

    /// Makes the samples of a Lab image RGB, by what makes its values of
    /// each channel's samples.
    fn lab_to_rgb(data: &mut [u8], terms: [(f32, f32); 3]) {
        let space = ColorSpace::Lab(Lab { range: LAB_RANGE });
        for pixel in data.chunks_exact_mut(terms.len()) {
            let value = |index: usize| {
                let (factor, term) = terms[index];
                f32::from(pixel[index]) / f32::from(u8::MAX) * factor + term
            };
            let rgb = space.to_rgb(&[value(0), value(1), value(2)]);
            for (sample, channel) in pixel.iter_mut().zip(rgb) {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a share of 255")]
                let level = (channel * f32::from(u8::MAX) + 0.5) as u8;
                *sample = level;
            }
        }
    }

    fn failure_error(filter: &'static str, failure: Failure) -> Error {
        match failure {
            Failure::Cancelled => Error::Cancelled,
            Failure::Damaged(reason) => Error::corrupt(filter, reason),
            Failure::Exhausted => Error::corrupt(filter, "it takes too much work"),
        }
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(all(test, feature = "codecs"))]
mod tests {
    use super::enabled::BitRows;

    #[test]
    fn test_packed_samples_keep_their_levels() {
        // 4-bit levels 0, 1 and 15 from their 8-bit scaling, in rows of
        // three that each start on a byte.
        let packed = super::enabled::pack(&[0, 17, 255, 255, 17, 0], 3, 4);
        assert_eq!(packed, [0x01, 0xF0, 0xF1, 0x00]);
    }

    #[test]
    fn test_flipped_runs_cross_byte_edges() {
        let mut row = [0_u8; 3];
        super::enabled::flip_bits(&mut row, 3, 21);
        assert_eq!(row, [0b0001_1111, 0b1111_1111, 0b1111_1000]);
        let mut row = [0_u8; 1];
        super::enabled::flip_bits(&mut row, 2, 5);
        assert_eq!(row, [0b0011_1000]);
    }

    #[test]
    fn test_fax_rows_pack_black_runs_most_significant_first() {
        // Pixels 2 and 3 of 10 are black: 0 bits in PDF's gray.
        let mut rows = BitRows::new(10, false);
        rows.push_row(&[2, 4]);
        // Pixels past column 10 are padding, left white.
        assert_eq!(rows.data, [0b1100_1111, 0b1111_1111]);
        // With `/BlackIs1`, black pixels are the 1 bits.
        let mut rows = BitRows::new(10, true);
        rows.push_row(&[2, 4]);
        assert_eq!(rows.data, [0b0011_0000, 0b0000_0000]);
    }
}
