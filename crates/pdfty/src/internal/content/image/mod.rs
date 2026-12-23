//! Image XObjects and inline images, decoded to RGBA.
//!
//! Core runs the general filters; this module finishes the chain with the
//! image codecs, each its own module but for JPEG, reads the samples at
//! any bit depth, converts them through the image's color space, and
//! applies its soft mask, stencil mask or color key as alpha.

#[cfg(feature = "codecs")]
mod bits;
#[cfg(feature = "codecs")]
mod ccitt;
mod codecs;
#[cfg(feature = "codecs")]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "places and counts of pixels, all checked against a bitmap's size"
)]
mod jbig2;
#[cfg(feature = "codecs")]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "places and counts of pixels, and samples clamped to their depth"
)]
mod jpx;
#[cfg(feature = "codecs")]
mod mq;
pub mod samples;
#[cfg(feature = "codecs")]
mod work;

use std::borrow::Cow;
use std::num::NonZeroU32;

use crate::internal::core::error::{Error, Result};
use crate::internal::core::error::{FilterFailure, ImageError, LimitExceeded, LimitKind};
use crate::internal::core::filter::{Filter, decode, filter_steps};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, Stream};
use bytes::Bytes;
use jpeg_decoder::PixelFormat;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace as JpegColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::internal::content::color::{ColorSpace, Plane, Rgba};
use crate::internal::content::image::samples::Samples;
use crate::internal::content::stream::resolve_filters;

// ========================================================================
// Constants
// ========================================================================

const BITS_PER_BYTE: u64 = 8;
const RGBA: usize = 4;
const OPAQUE: u8 = u8::MAX;
/// The middle of a unit range.
const HALF: f32 = 0.5;

/// Inline images abbreviate their keys; each pair is the full key and its
/// abbreviation.
const KEYS: [(&[u8], &[u8]); 9] = [
    (b"BitsPerComponent", b"BPC"),
    (b"ColorSpace", b"CS"),
    (b"Decode", b"D"),
    (b"DecodeParms", b"DP"),
    (b"Filter", b"F"),
    (b"Height", b"H"),
    (b"ImageMask", b"IM"),
    (b"Interpolate", b"I"),
    (b"Width", b"W"),
];

/// Components assumed when an image names no color space.
const DEFAULT_COMPONENTS: usize = 3;
/// Components in a CMYK pixel.
const CMYK: usize = 4;
/// How many times smaller than its size a JPEG must show, each way, to be
/// decoded at a reduced scale, which saves decoding pixels never shown.
const JPEG_REDUCTION: u32 = 2;
/// Components in a gray pixel.
const GRAY: usize = 1;
/// Components in an RGB pixel.
const RGB: usize = 3;
/// The chroma value meaning no color, in JFIF's YCbCr.
const CHROMA_ZERO: f32 = 128.0;
/// JFIF's weights from chroma to red, green and blue.
const CR_TO_R: f32 = 1.402;
const CB_TO_G: f32 = 0.344_136;
const CR_TO_G: f32 = 0.714_136;
const CB_TO_B: f32 = 1.772;

/// The marker of Adobe's APP14 segment, whose CMYK JPEGs store inverted
/// components.
const ADOBE_MARKER: &[u8] = b"\xFF\xEEAdobe";
/// A JPEG marker: 0xFF and a code.
const JPEG_MARKER_LEN: usize = 2;
/// A marker and its segment's two-byte length.
const JPEG_SEGMENT_HEADER: usize = 4;
/// Where a frame's height lies from its marker: after the length and
/// the sample precision.
const JPEG_FRAME_HEIGHT_OFFSET: usize = 5;

// ========================================================================
// Data Structures
// ========================================================================

/// A decoded image: rows top to bottom, four bytes per pixel, R, G, B and
/// A, not premultiplied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    /// `width * height * 4` bytes.
    pub data: Vec<u8>,
    /// Whether any pixel may not be opaque.
    pub has_alpha: bool,
    /// Rows of pixels.
    pub height: u32,
    /// Whether `/Interpolate` asks for smoothing when it is enlarged.
    pub interpolate: bool,
    /// Whether the alpha is a separate mask image's, which shrinks apart
    /// from the colors: a shrunk pixel's color is then the plain
    /// average, not one weighted by alpha as a codec's alpha weights it.
    pub mask_alpha: bool,
    /// Pixels per row.
    pub width: u32,
}

/// A mask's alpha, one byte a pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AlphaImage {
    /// `width * height` bytes.
    pub(crate) data: Vec<u8>,
    pub(crate) height: u32,
    pub(crate) width: u32,
}

/// What decoding an image needs besides its dictionary and data.
pub(crate) struct ImageContext<'a> {
    /// The fill color, which a stencil mask paints with.
    pub(crate) fill: Rgba,
    /// The plane the image is drawn on, if the page is drawn as two.
    pub(crate) plane: Option<Plane>,
    /// Reads a `/ColorSpace` value, which an inline image may give as the
    /// name of a resource.
    pub(crate) space_of: &'a dyn Fn(&Object) -> Result<Option<ColorSpace>>,
    /// The most pixels wide and tall the image shows at, if known: an
    /// image larger than that without masks is averaged down to it.
    pub(crate) size: Option<[u32; 2]>,
    pub(crate) store: &'a Store,
}

// ========================================================================
// Decoding
// ========================================================================

/// Decodes an image with dictionary `dict` and encoded `data`.
pub(crate) fn decode_image(context: &ImageContext<'_>, dict: &Dictionary, data: Bytes) -> Result<RgbaImage> {
    let mut dict = expand_keys(context.store, dict)?;
    resolve_filters(context.store, &mut dict)?;
    let is_mask = dict.get(b"ImageMask").is_some_and(|mask| matches!(mask, Object::Boolean(true)));
    if is_mask {
        let samples = read_samples(context.store, &dict, data, Some(1), Some(1), false, None)?;
        return Ok(stencil_image(&samples, decode_array(&dict).as_deref(), context.fill, context.size));
    }
    let space = match dict.get(b"ColorSpace") {
        Some(space) => (context.space_of)(space)?,
        None => None,
    };
    let space_components = space.as_ref().map(ColorSpace::components);
    let resolve_palette = !matches!(space, Some(ColorSpace::Indexed(_)));
    // A color key is matched against each sample, so a keyed image keeps
    // its size; a mask image shrinks with it, to the same size.
    let keyed = matches!(dict.get(b"Mask"), Some(Object::Array(_)));
    let size = context.size.filter(|_| !keyed);
    let samples = read_samples(context.store, &dict, data, space_components, None, resolve_palette, size)?;
    // An Indexed image reads its indices as they are.
    let samples = if is_jpx(&dict) && !matches!(space, Some(ColorSpace::Indexed(_))) {
        samples.shifted_to_bytes()?
    } else {
        samples
    };
    // A JPEG or JPX image without a color space says its own.
    let space = space.unwrap_or(match samples.components {
        1 => ColorSpace::DeviceGray,
        4 => ColorSpace::cmyk_of(context.store)?,
        _ => ColorSpace::DeviceRgb,
    });
    let mut image = samples.to_rgba(&space, decode_array(&dict).as_deref(), size, context.plane);
    image.interpolate = matches!(dict.get(b"Interpolate"), Some(Object::Boolean(true)));
    apply_masks(context, &dict, &samples, &space, &mut image)?;
    Ok(image)
}

/// The dictionary with every abbreviated key written out, and every value
/// resolved, so the rest reads one form. Where a key appears both ways,
/// the abbreviation wins.
fn expand_keys(store: &Store, dict: &Dictionary) -> Result<Dictionary> {
    let mut out = Dictionary::new();
    let abbreviation = |key: &Name| KEYS.iter().find(|(_, short)| *short == key.as_bytes()).map(|(full, _)| *full);
    // Full keys first, so the abbreviations then replace them.
    for abbreviated in [false, true] {
        for (key, value) in dict.iter() {
            let full = abbreviation(key);
            if full.is_some() == abbreviated {
                out.insert(Name::from(full.unwrap_or(key.as_bytes())), Object::clone(&*store.resolve(value)?));
            }
        }
    }
    Ok(out)
}

/// Whether the image's last filter is `JPXDecode`, whose samples of a few
/// bits widen by shifting: see [`Samples::shifted_to_bytes`].
fn is_jpx(dict: &Dictionary) -> bool {
    let last = match dict.get(b"Filter") {
        Some(Object::Array(filters)) => filters.last(),
        filter => filter,
    };
    matches!(last, Some(Object::Name(name)) if name.as_bytes() == b"JPXDecode")
}

fn decode_array(dict: &Dictionary) -> Option<Vec<f32>> {
    #[expect(clippy::cast_possible_truncation, reason = "decode ranges are f32")]
    dict.get(b"Decode")?.as_array().ok()?.iter().map(|value| value.as_number().ok().map(|value| value as f32)).collect()
}

/// Runs the filters and reads the samples. `components` is the color
/// space's count if named; `bits` forces the depth, as a stencil mask's is
/// 1; `resolve_palette` expands an embedded JPEG 2000 palette. `size` is
/// the most pixels the image shows at, which a codec that can decode at a
/// lower resolution may use.
fn read_samples(
    store: &Store,
    dict: &Dictionary,
    data: Bytes,
    components: Option<usize>,
    bits: Option<u8>,
    resolve_palette: bool,
    size: Option<[u32; 2]>,
) -> Result<Samples> {
    let dimension = |key: &[u8]| -> Result<u32> {
        let value = dict.get(key).and_then(|value| value.as_integer().ok()).unwrap_or(0);
        u32::try_from(value).ok().filter(|&value| value > 0).ok_or(Error::Image(ImageError::NoSize))
    };
    let (width, height) = (dimension(b"Width")?, dimension(b"Height")?);
    let max_bytes = store.limits().max_decoded_size;
    let steps = filter_steps(dict)?;
    let last_image = steps.last().and_then(|step| match &step.filter {
        Filter::Image(name) => Some(name.as_bytes()),
        Filter::Ascii85 | Filter::AsciiHex | Filter::Crypt | Filter::Flate | Filter::Lzw | Filter::RunLength => None,
    });
    let is_jpeg = last_image == Some(b"DCTDecode");
    let is_bilevel = matches!(last_image, Some(b"CCITTFaxDecode" | b"JBIG2Decode")) || bits == Some(1);
    let bpc = if is_bilevel {
        1_u64
    } else {
        u64::from(
            bits.or_else(|| {
                let bpc = dict.get(b"BitsPerComponent").and_then(|bpc| bpc.as_integer().ok());
                bpc.and_then(|bpc| u8::try_from(bpc).ok())
            })
            .unwrap_or(8),
        )
    };
    let sample_components = if is_bilevel { 1_u64 } else { components.unwrap_or(DEFAULT_COMPONENTS) as u64 };
    let row_bytes = u64::from(width).saturating_mul(sample_components).saturating_mul(bpc).div_ceil(BITS_PER_BYTE);
    let sample_bytes = row_bytes.saturating_mul(u64::from(height));
    let [rgba_w, rgba_h] = match size {
        Some([sw, sh]) if resolve_palette || bits.is_some() => [width.min(sw.max(1)), height.min(sh.max(1))],
        _ => [width, height],
    };
    let rgba_bytes = u64::from(rgba_w).saturating_mul(u64::from(rgba_h)).saturating_mul(RGBA as u64);
    let too_large = sample_bytes > max_bytes || rgba_bytes > max_bytes;
    let too_large_error = || {
        let limit = max_bytes / RGBA as u64;
        Error::Limit(LimitExceeded { kind: LimitKind::ImageSize, limit })
    };
    // A JPEG may shrink as it decodes, so its size is judged after.
    if too_large && !(is_jpeg && size.is_some()) {
        return Err(too_large_error());
    }
    let decoded = decode(data, &steps, store.limits())?;
    let step = decoded.remaining.first();
    match step.map(|step| &step.filter) {
        None => {
            let bpc = bits.or_else(|| {
                let bpc = dict.get(b"BitsPerComponent").and_then(|bpc| bpc.as_integer().ok());
                bpc.and_then(|bpc| u8::try_from(bpc).ok())
            });
            Samples::new(decoded.data, width, height, components.unwrap_or(DEFAULT_COMPONENTS), bpc.unwrap_or(8))
        }
        Some(Filter::Image(name)) if name.as_bytes() == b"DCTDecode" => {
            let limit = store.limits().max_decoded_size;
            if let Some(samples) =
                size.and_then(|size| decode_jpeg_reduced(&decoded.data, [width, height], size, limit))
            {
                return Ok(samples);
            }
            if too_large {
                return Err(too_large_error());
            }
            decode_jpeg(&decoded.data, width, height)
        }
        Some(Filter::Image(name)) => {
            let params = step.map(|step| &step.params).cloned().unwrap_or_default();
            let hint = if bits.is_some() { None } else { components };
            codecs::decode(store, name.as_bytes(), &params, &decoded.data, [width, height], hint, resolve_palette, size)
        }
        Some(other) => Err(Error::filter(other.name(), FilterFailure::WrongStream)),
    }
}

/// Decodes a JPEG to 8-bit samples in its own components: gray, RGB or
/// CMYK.
fn decode_jpeg(data: &[u8], width: u32, height: u32) -> Result<Samples> {
    let jpeg_error = |error: &dyn std::fmt::Debug| Error::corrupt("DCTDecode", format!("{error:?}"));
    let limits = DecoderOptions::default()
        .set_max_width(usize::try_from(width).unwrap_or(usize::MAX).max(1))
        .set_max_height(usize::try_from(height).unwrap_or(usize::MAX).max(1));
    let data = with_frame_height(data, height);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data.as_ref()), limits);
    decoder.decode_headers().map_err(|error| jpeg_error(&error))?;
    let frame = decoder.info().map_or(0, |info| info.components);
    // The frame's component count picks the model. An Adobe marker without
    // a color transform reads as CMYK whatever the frame holds, but the
    // decoder reads three such components as RGB and one as gray; a frame
    // of an unusual count has no model, and its components are samples as
    // they stand.
    let output = match (usize::from(frame), decoder.input_colorspace(), NonZeroU32::new(u32::from(frame))) {
        (GRAY, _, _) => JpegColorSpace::Luma,
        (RGB, _, _) => JpegColorSpace::RGB,
        // The decoder keeps YCCK as it is, to be converted here.
        (CMYK, Some(JpegColorSpace::YCCK), _) => JpegColorSpace::YCCK,
        (CMYK, _, _) => JpegColorSpace::CMYK,
        (_, _, Some(bands)) => JpegColorSpace::MultiBand(bands),
        (_, _, None) => JpegColorSpace::RGB,
    };
    decoder.set_options(limits.jpeg_set_out_colorspace(output));
    let mut pixels = decoder.decode().map_err(|error| jpeg_error(&error))?;
    let info = decoder.info().ok_or_else(|| jpeg_error(&"no header"))?;
    if output == JpegColorSpace::YCCK {
        pixels.as_chunks_mut::<CMYK>().0.iter_mut().for_each(ycck_to_cmyk);
    }
    let components = output.num_components();
    // Adobe's CMYK JPEGs store each component inverted.
    if components == 4 && data.windows(ADOBE_MARKER.len()).any(|window| window == ADOBE_MARKER) {
        for value in &mut pixels {
            *value = u8::MAX - *value;
        }
    }
    Samples::new(Bytes::from(pixels), u32::from(info.width), u32::from(info.height), components, 8)
}

/// Decodes a gray or color JPEG of `width` by `height` that shows at
/// `size` or less, each way, at the smallest of the reduced scales its DCT
/// allows, 1/2, 1/4 or 1/8, that still covers `size`.
/// `None` when it shows larger, has another kind of frame, or fails here,
/// for the full decoder to try.
fn decode_jpeg_reduced(data: &[u8], [width, height]: [u32; 2], size: [u32; 2], limit: u64) -> Option<Samples> {
    let [shown_width, shown_height] = size;
    if shown_width.saturating_mul(JPEG_REDUCTION) > width || shown_height.saturating_mul(JPEG_REDUCTION) > height {
        return None;
    }
    let data = with_frame_height(data, height);
    let mut decoder = jpeg_decoder::Decoder::new(data.as_ref());
    decoder.set_max_decoding_buffer_size(usize::try_from(limit).unwrap_or(usize::MAX));
    decoder.read_info().ok()?;
    let components = match decoder.info()?.pixel_format {
        PixelFormat::L8 => 1,
        PixelFormat::RGB24 => 3,
        PixelFormat::CMYK32 | PixelFormat::L16 => return None,
    };
    let request = |shown: u32| u16::try_from(shown.max(1)).unwrap_or(u16::MAX);
    decoder.scale(request(shown_width), request(shown_height)).ok()?;
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    Samples::new(Bytes::from(pixels), u32::from(info.width), u32::from(info.height), components, 8).ok()
}

/// The JPEG with its frame height cut to the image's `height` when the
/// frame states more, as a scanner does that writes a placeholder and
/// gives the real height in a later DNL marker.
fn with_frame_height(data: &[u8], height: u32) -> Cow<'_, [u8]> {
    let Ok(height) = u16::try_from(height) else { return Cow::Borrowed(data) };
    let mut at = JPEG_MARKER_LEN;
    while let Some(&[0xFF, marker, length_high, length_low]) = data.get(at..at + JPEG_SEGMENT_HEADER) {
        let is_frame = (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker);
        let height_at = at + JPEG_FRAME_HEIGHT_OFFSET;
        if is_frame {
            let Some(&[high, low]) = data.get(height_at..height_at + 2) else { break };
            if u16::from_be_bytes([high, low]) <= height {
                break;
            }
            let mut patched = data.to_vec();
            patched[height_at..height_at + 2].copy_from_slice(&height.to_be_bytes());
            return Cow::Owned(patched);
        }
        at += JPEG_MARKER_LEN + usize::from(u16::from_be_bytes([length_high, length_low]));
    }
    Cow::Borrowed(data)
}

/// Converts a YCCK pixel to CMYK in place: the luma and chroma give red,
/// green and blue as in JFIF, whose complements are cyan, magenta and
/// yellow; black stays.
fn ycck_to_cmyk(pixel: &mut [u8; CMYK]) {
    let [y, cb, cr] = [pixel[0], pixel[1], pixel[2]].map(f32::from);
    let (cb, cr) = (cb - CHROMA_ZERO, cr - CHROMA_ZERO);
    let rgb = [y + CR_TO_R * cr, y - CB_TO_G * cb - CR_TO_G * cr, y + CB_TO_B * cb];
    for (ink, value) in pixel.iter_mut().zip(rgb) {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to a byte")]
        let value = value.round().clamp(0.0, f32::from(u8::MAX)) as u8;
        *ink = u8::MAX - value;
    }
}

// ========================================================================
// Masks
// ========================================================================

/// A stencil mask: the fill color where the mask paints, clear elsewhere,
/// shrunk to `size` when shown smaller than its samples. With the default
/// `/Decode [0 1]` a sample of 0 paints.
fn stencil_image(samples: &Samples, decode: Option<&[f32]>, fill: Rgba, size: Option<[u32; 2]>) -> RgbaImage {
    let paints_on_one = decode.and_then(|decode| decode.first()).is_some_and(|&first| first > HALF);
    let coverage: [f32; 2] = if paints_on_one { [0.0, 1.0] } else { [1.0, 0.0] };
    let mask = samples.to_alpha(Some(&coverage), size);
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a color channel in 0..=255")]
    let channel = |value: f32| (value.clamp(0.0, 1.0) * f32::from(u8::MAX)).round() as u8;
    let color = [channel(fill.r), channel(fill.g), channel(fill.b)];
    let fill_alpha = u16::from(channel(fill.a));
    let opaque = u16::from(u8::MAX);
    let mut data = Vec::with_capacity(mask.data.len() * RGBA);
    for &alpha in &mask.data {
        data.extend_from_slice(&color);
        #[expect(clippy::cast_possible_truncation, reason = "product of two bytes divided by 255 fits in u8")]
        let combined = ((u16::from(alpha) * fill_alpha + opaque / 2) / opaque) as u8;
        data.push(combined);
    }
    RgbaImage { data, has_alpha: true, height: mask.height, interpolate: false, mask_alpha: false, width: mask.width }
}

/// Applies `/SMask`, or a `/Mask` stencil or color key, as alpha. An
/// image in `space` whose soft mask names a `/Matte` has its colors
/// unblended from it.
fn apply_masks(
    context: &ImageContext<'_>,
    dict: &Dictionary,
    samples: &Samples,
    space: &ColorSpace,
    image: &mut RgbaImage,
) -> Result<()> {
    if let Some(Object::Stream(mask)) = dict.get(b"SMask") {
        let alpha = mask_alpha(context, mask, false)?;
        // The matte holds only for a mask the image's size.
        let same_size = (alpha.width, alpha.height) == (image.width, image.height);
        set_alpha(image, &alpha);
        if let Some(matte) = matte_rgb(context, &mask.dict, space).filter(|_| same_size) {
            unblend_matte(image, matte);
        }
        return Ok(());
    }
    match dict.get(b"Mask") {
        Some(Object::Stream(mask)) => {
            let alpha = mask_alpha(context, mask, true)?;
            set_alpha(image, &alpha);
        }
        Some(Object::Array(ranges)) => apply_color_key(samples, ranges, image),
        Some(_) | None => {}
    }
    Ok(())
}

/// A soft mask's gray samples, or where a stencil mask paints, as alpha,
/// shrunk as its image is for the size it shows at.
fn mask_alpha(context: &ImageContext<'_>, mask: &Stream, stencil: bool) -> Result<AlphaImage> {
    let mut dict = expand_keys(context.store, &mask.dict)?;
    resolve_filters(context.store, &mut dict)?;
    let decode = decode_array(&dict);
    let samples =
        read_samples(context.store, &dict, mask.data.clone(), Some(1), stencil.then_some(1), false, context.size)?;
    let samples = if is_jpx(&dict) && !stencil { samples.shifted_to_bytes()? } else { samples };
    if !stencil {
        return Ok(samples.to_alpha(decode.as_deref(), context.size));
    }
    // A stencil paints where its samples are 0, or 1 if `/Decode` inverts.
    let paints_on_one = decode.as_deref().and_then(<[f32]>::first).is_some_and(|&first| first > HALF);
    let coverage: [f32; 2] = if paints_on_one { [0.0, 1.0] } else { [1.0, 0.0] };
    Ok(samples.to_alpha(Some(&coverage), context.size))
}

/// A soft mask's `/Matte`, the color its image was blended with, in the
/// image's `space` and turned to RGB as the image is; `None` without one,
/// or with a count of components other than the space's.
fn matte_rgb(context: &ImageContext<'_>, mask: &Dictionary, space: &ColorSpace) -> Option<[u8; 3]> {
    let matte = context.store.resolve(mask.get(b"Matte")?).ok()?;
    #[expect(clippy::cast_possible_truncation, reason = "color components are f32 throughout")]
    let components: Vec<f32> =
        matte.as_array().ok()?.iter().filter_map(|value| value.as_number().ok()).map(|value| value as f32).collect();
    if components.len() != space.components() {
        return None;
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a color channel in 0..=255")]
    Some(space.to_drawn(&components, context.plane).map(|value| (value * f32::from(u8::MAX)).round() as u8))
}

/// Undoes a soft mask's matte: each color was stored blended with `matte`
/// by its alpha, `matte + alpha * (color - matte)`, and is divided back out.
fn unblend_matte(image: &mut RgbaImage, matte: [u8; 3]) {
    let opaque = i32::from(OPAQUE);
    for pixel in image.data.as_chunks_mut::<RGBA>().0 {
        let alpha = i32::from(pixel[3]);
        for (channel, &matte) in pixel[..3].iter_mut().zip(&matte) {
            let matte = i32::from(matte);
            let color = if alpha == 0 { matte } else { matte + (i32::from(*channel) - matte) * opaque / alpha };
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to a byte")]
            let color = color.clamp(0, opaque) as u8;
            *channel = color;
        }
    }
}

/// Copies `mask`'s alpha onto `image`, scaling it by nearest neighbor if
/// the sizes differ.
fn set_alpha(image: &mut RgbaImage, mask: &AlphaImage) {
    // A finer mask keeps its detail: the image grows to it.
    if mask.width > image.width || mask.height > image.height {
        *image = enlarged(image, mask.width.max(image.width), mask.height.max(image.height));
    }
    image.has_alpha = true;
    image.mask_alpha = true;
    if (mask.width, mask.height) == (image.width, image.height) {
        for (pixel, &alpha) in image.data.as_chunks_mut::<RGBA>().0.iter_mut().zip(&mask.data) {
            pixel[3] = alpha;
        }
        return;
    }
    let (width, height) = (u64::from(image.width), u64::from(image.height));
    #[expect(clippy::cast_possible_truncation, reason = "indices within the mask")]
    let columns: Vec<usize> = (0..width).map(|x| (x * u64::from(mask.width) / width) as usize).collect();
    for (y, row) in (0..height).zip(image.data.chunks_exact_mut(image.width as usize * RGBA)) {
        #[expect(clippy::cast_possible_truncation, reason = "an index within the mask")]
        let mask_row = (y * u64::from(mask.height) / height) as usize * mask.width as usize;
        for (pixel, &column) in row.as_chunks_mut::<RGBA>().0.iter_mut().zip(&columns) {
            pixel[3] = mask.data.get(mask_row + column).copied().unwrap_or(OPAQUE);
        }
    }
}

/// The image scaled up to `width` by `height`, each pixel repeated.
#[expect(clippy::cast_possible_truncation, reason = "indices within the source image")]
fn enlarged(image: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    let row_len = image.width as usize * RGBA;
    let columns: Vec<usize> =
        (0..u64::from(width)).map(|x| (x * u64::from(image.width) / u64::from(width)) as usize * RGBA).collect();
    let mut data = Vec::with_capacity(width as usize * height as usize * RGBA);
    for y in 0..u64::from(height) {
        let row = &image.data[(y * u64::from(image.height) / u64::from(height)) as usize * row_len..][..row_len];
        for &column in &columns {
            data.extend_from_slice(&row[column..column + RGBA]);
        }
    }
    RgbaImage {
        data,
        has_alpha: image.has_alpha,
        height,
        interpolate: image.interpolate,
        mask_alpha: image.mask_alpha,
        width,
    }
}

/// `/Mask [min max ...]`: pixels whose every raw sample lies in its range
/// are clear.
fn apply_color_key(samples: &Samples, ranges: &[Object], image: &mut RgbaImage) {
    let ranges: Vec<u16> = ranges.iter().filter_map(|value| value.as_integer().ok()?.try_into().ok()).collect();
    if ranges.len() < samples.components * 2 {
        return;
    }
    for y in 0..samples.height {
        for x in 0..samples.width {
            let keyed = (0..samples.components).all(|component| {
                let value = samples.get(x, y, component);
                ranges[component * 2] <= value && value <= ranges[component * 2 + 1]
            });
            if keyed {
                let pixel = (y as usize * samples.width as usize + x as usize) * RGBA;
                image.data[pixel + 3] = 0;
                image.has_alpha = true;
            }
        }
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;

    use super::*;

    #[test]
    fn test_abbreviated_key_wins_over_its_full_name() {
        let store = Store::new(Limits::default());
        // In either order, /W gives the width and /Height stays.
        for pairs in [[(&b"W"[..], 20), (b"Width", 10)], [(b"Width", 10), (b"W", 20)]] {
            let mut dict = Dictionary::from_iter(pairs.map(|(key, value)| (Name::from(key), Object::Integer(value))));
            dict.insert(b"Height", 5);
            let expanded = expand_keys(&store, &dict).unwrap();
            assert_eq!(expanded.get(b"Width"), Some(&Object::Integer(20)));
            assert_eq!(expanded.get(b"Height"), Some(&Object::Integer(5)));
            assert!(expanded.get(b"W").is_none());
        }
    }

    #[test]
    fn test_ycck_converts_through_rgb_keeping_black() {
        // Neutral chroma: the luma's complement in every ink.
        let mut gray = [200, 128, 128, 30];
        ycck_to_cmyk(&mut gray);
        assert_eq!(gray, [55, 55, 55, 30]);
        // Strong red chroma: little cyan, much magenta and yellow.
        let mut red = [128, 128, 255, 0];
        ycck_to_cmyk(&mut red);
        assert!(red[0] < 10 && red[1] > 160 && red[2] > 120, "{red:?}");
    }

    #[test]
    fn test_jpeg_shown_at_half_decodes_at_half() {
        // A 16 by 16 gray JPEG, 200 on its left half and 100 on its right.
        const JPEG: [u8; 341] = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01,
            0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0xFF,
            0xC0, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00, 0x10, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00, 0x1F, 0x00, 0x00,
            0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02,
            0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03,
            0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11,
            0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08,
            0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18,
            0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45,
            0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67,
            0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
            0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9,
            0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9,
            0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8,
            0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01,
            0x00, 0x00, 0x3F, 0x00, 0xFE, 0x90, 0x2B, 0xF8, 0xDF, 0xAF, 0xEC, 0x82, 0xBF, 0x8D, 0xFA, 0xFF, 0xD9,
        ];
        let samples = decode_jpeg_reduced(&JPEG, [16, 16], [8, 8], u64::MAX).unwrap();
        assert_eq!((samples.width, samples.height, samples.components), (8, 8, 1));
        let near = |value: u16, expected: u16| value.abs_diff(expected) <= 2;
        assert!(near(samples.get(0, 3, 0), 200) && near(samples.get(7, 3, 0), 100));
        // Shown at more than half, it is left to the full decoder.
        assert!(decode_jpeg_reduced(&JPEG, [16, 16], [9, 8], u64::MAX).is_none());
    }

    #[test]
    fn test_two_component_jpeg_keeps_its_two_samples() {
        // An 8 by 8 frame of two components, 200 and 50, behind an Adobe
        // marker without a color transform, which reads as CMYK.
        const JPEG: [u8; 164] = [
            0xFF, 0xD8, 0xFF, 0xEE, 0x00, 0x0E, 0x41, 0x64, 0x6F, 0x62, 0x65, 0x00, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00,
            0xFF, 0xDB, 0x00, 0x43, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0xFF, 0xC0, 0x00,
            0x0E, 0x08, 0x00, 0x08, 0x00, 0x08, 0x02, 0x01, 0x11, 0x00, 0x02, 0x11, 0x00, 0xFF, 0xC4, 0x00, 0x14, 0x00,
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0A, 0xFF,
            0xC4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x02, 0x00, 0x00, 0x3F, 0x00, 0x48, 0x03, 0x1E,
            0xFF, 0xD9,
        ];
        let samples = decode_jpeg(&JPEG, 8, 8).unwrap();
        assert_eq!(samples.components, 2);
        for (x, y) in [(0, 0), (7, 0), (0, 7), (7, 7)] {
            assert_eq!([samples.get(x, y, 0), samples.get(x, y, 1)], [200, 50], "({x}, {y})");
        }
    }

    #[test]
    fn test_untransformed_rgb_jpeg_keeps_its_colors() {
        // An 8 by 8 frame of three components, (200, 50, 120), behind an
        // Adobe marker without a color transform: RGB as it stands.
        const JPEG: [u8; 172] = [
            0xFF, 0xD8, 0xFF, 0xEE, 0x00, 0x0E, 0x41, 0x64, 0x6F, 0x62, 0x65, 0x00, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00,
            0xFF, 0xDB, 0x00, 0x43, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0xFF, 0xC0, 0x00,
            0x11, 0x08, 0x00, 0x08, 0x00, 0x08, 0x03, 0x52, 0x11, 0x00, 0x47, 0x11, 0x00, 0x42, 0x11, 0x00, 0xFF, 0xC4,
            0x00, 0x15, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x0A, 0x07, 0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x52, 0x00, 0x47, 0x00, 0x42, 0x00,
            0x00, 0x3F, 0x00, 0x48, 0x03, 0x1E, 0x9F, 0xBF, 0xFF, 0xD9,
        ];
        let samples = decode_jpeg(&JPEG, 8, 8).unwrap();
        assert_eq!(samples.components, 3);
        let near = |value: u16, expected: u16| value.abs_diff(expected) <= 2;
        let pixel = [0, 1, 2].map(|component| samples.get(3, 3, component));
        assert!(near(pixel[0], 200) && near(pixel[1], 50) && near(pixel[2], 120), "{pixel:?}");
    }

    #[test]
    fn test_jpeg_placeholder_height_is_cut_to_the_image() {
        // SOI, an APP0 segment of two bytes, then a frame 65000 rows high.
        let jpeg =
            [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0xFD, 0xE8, 0x00, 0x10];
        let patched = with_frame_height(&jpeg, 300);
        assert_eq!(patched[13..15], 300_u16.to_be_bytes());
        assert_eq!(patched[..13], jpeg[..13]);
        // A frame within the image is left alone.
        assert!(matches!(with_frame_height(&jpeg, 65_000), Cow::Borrowed(_)));
    }

    #[test]
    fn test_masked_image_shrinks_with_its_mask() {
        // An 8 by 8 white image whose soft mask is clear on the left half,
        // shown at 2 by 2: both shrink to 2 by 2, and stay lined up. The
        // filter spreads the mask's edge a little into each half.
        let store = Store::new(Limits::default());
        let header = |width: i64| {
            Dictionary::from_iter([
                (Name::from(b"Width"), Object::Integer(width)),
                (Name::from(b"Height"), Object::Integer(8)),
                (Name::from(b"BitsPerComponent"), Object::Integer(8)),
                (Name::from(b"ColorSpace"), Object::Name(Name::from(b"DeviceGray"))),
            ])
        };
        let mask: Vec<u8> = (0..64).map(|index| if index % 8 < 4 { 0 } else { 255 }).collect();
        let mut dict = header(8);
        dict.insert(b"SMask", Object::Stream(Stream::new(header(8), mask)));
        let gray = |_: &Object| -> Result<Option<ColorSpace>> { Ok(Some(ColorSpace::DeviceGray)) };
        let white = Rgba { a: 1.0, b: 1.0, g: 1.0, r: 1.0 };
        let context = ImageContext { fill: white, plane: None, size: Some([2, 2]), space_of: &gray, store: &store };
        let image = decode_image(&context, &dict, Bytes::from(vec![255; 64])).unwrap();
        assert_eq!((image.width, image.height), (2, 2));
        let alphas: Vec<u8> = image.data.chunks(RGBA).map(|pixel| pixel[3]).collect();
        assert_eq!(alphas, [22, 233, 22, 233]);
    }

    #[test]
    fn test_soft_mask_matte_is_unblended_from_the_colors() {
        // A gray of 200 stored blended with a black matte by an alpha of
        // half, as 100, reads as 200 again; a clear pixel takes the matte.
        let store = Store::new(Limits::default());
        let header = Dictionary::from_iter([
            (Name::from(b"Width"), Object::Integer(2)),
            (Name::from(b"Height"), Object::Integer(1)),
            (Name::from(b"BitsPerComponent"), Object::Integer(8)),
            (Name::from(b"ColorSpace"), Object::Name(Name::from(b"DeviceGray"))),
        ]);
        let mut mask = header.clone();
        mask.insert(b"Matte", Object::Array(vec![Object::Integer(0)]));
        let mut dict = header;
        dict.insert(b"SMask", Object::Stream(Stream::new(mask, vec![128, 0])));
        let gray = |_: &Object| -> Result<Option<ColorSpace>> { Ok(Some(ColorSpace::DeviceGray)) };
        let white = Rgba { a: 1.0, b: 1.0, g: 1.0, r: 1.0 };
        let context = ImageContext { fill: white, plane: None, size: None, space_of: &gray, store: &store };
        let image = decode_image(&context, &dict, Bytes::from(vec![100, 90])).unwrap();
        assert_eq!(image.data, [199, 199, 199, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn test_finer_mask_keeps_its_detail() {
        // One red pixel under a 2 by 1 mask, clear then opaque.
        let mut image = RgbaImage {
            data: vec![255, 0, 0, 255],
            has_alpha: false,
            height: 1,
            interpolate: false,
            mask_alpha: false,
            width: 1,
        };
        let mask = AlphaImage { data: vec![0, 255], height: 1, width: 2 };
        set_alpha(&mut image, &mask);
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.data, [255, 0, 0, 0, 255, 0, 0, 255]);
    }

    #[test]
    fn test_stencil_paints_zero_samples_unless_decode_inverts() {
        let red = Rgba { a: 1.0, b: 0.0, g: 0.0, r: 1.0 };
        let samples = Samples::new(Bytes::from_static(&[0b0100_0000]), 2, 1, 1, 1).unwrap();
        let alphas = |decode: Option<&[f32]>| {
            let image = stencil_image(&samples, decode, red, None);
            [image.data[3], image.data[7]]
        };
        assert_eq!(alphas(None), [255, 0]);
        assert_eq!(alphas(Some(&[1.0, 0.0])), [0, 255]);
    }
}
