//! The TIFF and PNG predictors of the Flate and LZW filters.

use crate::internal::core::error::{Error, Result};
use crate::internal::core::limits::Limits;
use crate::internal::core::syntax::Dictionary;

// ========================================================================
// Constants
// ========================================================================

const BITS_PER_BYTE: usize = 8;
const DEFAULT_BITS_PER_COMPONENT: i64 = 8;
const MAX_COLORS: i64 = 32;
const PNG_PREDICTOR_MIN: i64 = 10;
const TIFF_PREDICTOR: i64 = 2;

// ========================================================================
// Data Structures
// ========================================================================

/// The row layout a predictor works on.
#[derive(Clone, Copy, Debug)]
struct RowLayout {
    bits_per_component: usize,
    colors: usize,
    /// Bytes per pixel, at least one.
    pixel_bytes: usize,
    row_bytes: usize,
    /// Samples per row: columns times colors.
    row_samples: usize,
}

/// The PNG filter type at the start of each row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PngFilter {
    Average,
    None,
    Paeth,
    Sub,
    Up,
}

// ========================================================================
// Predictors
// ========================================================================

/// Undoes the predictor named in `params`, if any.
pub(crate) fn apply(data: Vec<u8>, params: &Dictionary, limits: &Limits) -> Result<Vec<u8>> {
    let integer =
        |key: &[u8], default: i64| params.get(key).and_then(|value| value.as_integer().ok()).unwrap_or(default);
    let predictor = integer(b"Predictor", 1);
    if predictor != TIFF_PREDICTOR && predictor < PNG_PREDICTOR_MIN {
        return Ok(data);
    }
    let layout = RowLayout::new(
        integer(b"Colors", 1),
        integer(b"BitsPerComponent", DEFAULT_BITS_PER_COMPONENT),
        integer(b"Columns", 1),
    )?;
    limits.check_cancelled()?;
    if predictor == TIFF_PREDICTOR { Ok(undo_tiff(data, layout)) } else { Ok(undo_png(&data, layout)) }
}

fn undo_png(data: &[u8], layout: RowLayout) -> Vec<u8> {
    // A row wider than the data is one short row, so the row above it is
    // never wider than the data either, whatever `/Columns` claims.
    let (stride, pixel) = (layout.row_bytes.min(data.len()), layout.pixel_bytes);
    let mut out = Vec::with_capacity(data.len() / (stride + 1) * stride + stride);
    let first_previous = vec![0_u8; stride];
    // Each row is one filter byte and then the row; a short last row is kept.
    for chunk in data.chunks(stride + 1) {
        let Some((&filter, row)) = chunk.split_first() else { continue };
        let start = out.len();
        out.extend_from_slice(row);
        let (done, current) = out.split_at_mut(start);
        let previous = if start >= stride { &done[start - stride..] } else { &first_previous[..] };
        undo_png_row(PngFilter::from_byte(filter), current, &previous[..current.len()], pixel);
    }
    out
}

/// Undoes `filter` on `current` in place, given the row above.
fn undo_png_row(filter: PngFilter, current: &mut [u8], previous: &[u8], pixel: usize) {
    let lead = pixel.min(current.len());
    match filter {
        PngFilter::None => {}
        PngFilter::Sub => {
            for index in lead..current.len() {
                current[index] = current[index].wrapping_add(current[index - pixel]);
            }
        }
        PngFilter::Up => {
            for (value, &up) in current.iter_mut().zip(previous) {
                *value = value.wrapping_add(up);
            }
        }
        PngFilter::Average => {
            for (value, &up) in current[..lead].iter_mut().zip(previous) {
                *value = value.wrapping_add(up / 2);
            }
            for index in lead..current.len() {
                current[index] = current[index].wrapping_add(u8::midpoint(current[index - pixel], previous[index]));
            }
        }
        PngFilter::Paeth => {
            // With no left neighbors, Paeth predicts from above.
            for (value, &up) in current[..lead].iter_mut().zip(previous) {
                *value = value.wrapping_add(up);
            }
            for index in lead..current.len() {
                let prediction = paeth(current[index - pixel], previous[index], previous[index - pixel]);
                current[index] = current[index].wrapping_add(prediction);
            }
        }
    }
}

fn paeth(left: u8, up: u8, up_left: u8) -> u8 {
    let estimate = i16::from(left) + i16::from(up) - i16::from(up_left);
    let distance_left = (estimate - i16::from(left)).abs();
    let distance_up = (estimate - i16::from(up)).abs();
    let distance_up_left = (estimate - i16::from(up_left)).abs();
    if distance_left <= distance_up && distance_left <= distance_up_left {
        left
    } else if distance_up <= distance_up_left {
        up
    } else {
        up_left
    }
}

/// Undoes TIFF predictor 2 for 8 and 16 bits per component; other depths
/// are rare and returned as they are.
fn undo_tiff(mut data: Vec<u8>, layout: RowLayout) -> Vec<u8> {
    let component_bytes = layout.bits_per_component / BITS_PER_BYTE;
    if component_bytes == 0 {
        for row in data.chunks_mut(layout.row_bytes) {
            undo_tiff_bits(row, layout);
        }
        return data;
    }
    let step = layout.colors * component_bytes;
    for row in data.chunks_mut(layout.row_bytes) {
        for index in (step..row.len().saturating_sub(component_bytes - 1)).step_by(component_bytes) {
            if component_bytes == 1 {
                row[index] = row[index].wrapping_add(row[index - step]);
            } else {
                let left = u16::from_be_bytes([row[index - step], row[index - step + 1]]);
                let value = u16::from_be_bytes([row[index], row[index + 1]]).wrapping_add(left);
                row[index..index + 2].copy_from_slice(&value.to_be_bytes());
            }
        }
    }
    data
}

/// Undoes the TIFF predictor on a row of samples narrower than a byte:
/// each sample adds the one a pixel before, modulo its depth. The bits
/// that pad the row to a byte are left alone.
fn undo_tiff_bits(row: &mut [u8], layout: RowLayout) {
    let (bits, colors) = (layout.bits_per_component, layout.colors);
    let mask = (1_u16 << bits) - 1;
    // A short last row has fewer samples.
    let samples = layout.row_samples.min(row.len() * BITS_PER_BYTE / bits);
    let shift = |index: usize| BITS_PER_BYTE - bits - index * bits % BITS_PER_BYTE;
    for index in colors..samples {
        let read = |row: &[u8], index: usize| (u16::from(row[index * bits / BITS_PER_BYTE]) >> shift(index)) & mask;
        let value = (read(row, index) + read(row, index - colors)) & mask;
        let byte = &mut row[index * bits / BITS_PER_BYTE];
        #[expect(clippy::cast_possible_truncation, reason = "masked to under a byte")]
        let (clear, value) = ((mask << shift(index)) as u8, (value << shift(index)) as u8);
        *byte = (*byte & !clear) | value;
    }
}

// ========================================================================
// RowLayout
// ========================================================================

impl RowLayout {
    fn new(colors: i64, bits_per_component: i64, columns: i64) -> Result<Self> {
        let invalid = || Error::corrupt("predictor", "rows that do not fit the predictor");
        if !(1..=MAX_COLORS).contains(&colors) || ![1, 2, 4, 8, 16].contains(&bits_per_component) || columns < 1 {
            return Err(invalid());
        }
        let colors = usize::try_from(colors).map_err(|_| invalid())?;
        let bits_per_component = usize::try_from(bits_per_component).map_err(|_| invalid())?;
        let columns = usize::try_from(columns).map_err(|_| invalid())?;
        let bits_per_pixel = colors * bits_per_component;
        let row_bits = columns.checked_mul(bits_per_pixel).ok_or_else(invalid)?;
        Ok(Self {
            bits_per_component,
            pixel_bytes: bits_per_pixel.div_ceil(BITS_PER_BYTE).max(1),
            row_bytes: row_bits.div_ceil(BITS_PER_BYTE),
            row_samples: row_bits / bits_per_component,
            colors,
        })
    }
}

// ========================================================================
// PngFilter
// ========================================================================

impl PngFilter {
    /// An unknown filter type is read as none, as other readers do.
    fn from_byte(byte: u8) -> Self {
        match byte {
            1 => Self::Sub,
            2 => Self::Up,
            3 => Self::Average,
            4 => Self::Paeth,
            _ => Self::None,
        }
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn params(predictor: i64, colors: i64, columns: i64) -> Dictionary {
        let mut params = Dictionary::new();
        params.insert(b"Predictor", predictor);
        params.insert(b"Colors", colors);
        params.insert(b"Columns", columns);
        params
    }

    #[test]
    fn test_png_up_and_sub_rows() {
        // Row 1 with Sub over 1-byte pixels, row 2 with Up.
        let data = vec![1, 10, 5, 5, 2, 1, 1, 1];
        let out = apply(data, &params(12, 1, 3), &Limits::default()).unwrap();
        assert_eq!(out, vec![10, 15, 20, 11, 16, 21]);
    }

    #[test]
    fn test_png_row_wider_than_the_data_is_one_short_row() {
        // Without the cap, the row above the first is allocated at 4 TiB.
        let data = vec![1, 10, 5, 5];
        let out = apply(data, &params(12, 1, 1 << 42), &Limits::default()).unwrap();
        assert_eq!(out, vec![10, 15, 20]);
    }

    #[test]
    fn test_png_paeth_uses_three_neighbours() {
        let data = vec![0, 100, 50, 4, 1, 1];
        let out = apply(data, &params(15, 1, 2), &Limits::default()).unwrap();
        // Second row: first byte predicts from up (100), second from paeth(101, 50, 100) = 50.
        assert_eq!(out, vec![100, 50, 101, 51]);
    }

    #[test]
    fn test_png_rows_of_every_filter_match_the_definition() {
        // Two-byte pixels, three to a row, one row of each filter type,
        // the last cut short.
        let (pixel, stride) = (2, 6_usize);
        let mut data = Vec::new();
        for filter in 0..=4_u8 {
            data.push(filter);
            data.extend((0..6_u8).map(|index| filter.wrapping_mul(37).wrapping_add(index * 11)));
        }
        data.truncate(data.len() - 2);
        let out = apply(data.clone(), &params(15, 2, 3), &Limits::default()).unwrap();
        let mut expected: Vec<u8> = Vec::new();
        for (row, chunk) in data.chunks(stride + 1).enumerate() {
            let start = expected.len();
            for (index, &value) in chunk[1..].iter().enumerate() {
                let at = |back: usize, up: bool| -> u8 {
                    let Some(index) = index.checked_sub(back) else { return 0 };
                    if up {
                        if row == 0 { 0 } else { expected[start - stride + index] }
                    } else {
                        expected[start + index]
                    }
                };
                let (left, up, up_left) = (at(pixel, false), at(0, true), at(pixel, true));
                let prediction = match chunk[0] {
                    1 => left,
                    2 => up,
                    3 => u8::midpoint(left, up),
                    4 => paeth(left, up, up_left),
                    _ => 0,
                };
                expected.push(value.wrapping_add(prediction));
            }
        }
        assert_eq!(out, expected);
    }

    #[test]
    fn test_tiff_adds_left_pixel_per_component() {
        let data = vec![10, 20, 1, 2, 1, 2];
        let out = apply(data, &params(2, 2, 3), &Limits::default()).unwrap();
        assert_eq!(out, vec![10, 20, 11, 22, 12, 24]);
    }

    #[test]
    fn test_tiff_adds_left_sample_below_a_byte() {
        // One bit: ten samples, the row ending inside its second byte.
        let mut bits = params(2, 1, 10);
        bits.insert(b"BitsPerComponent", 1);
        let out = apply(vec![0x80, 0x80], &bits, &Limits::default()).unwrap();
        assert_eq!(out, vec![0xFF, 0x00]);
        // Two bits, RGB: 1 2 3 then deltas 1 1 1 wrap to 2 3 0.
        let mut bits = params(2, 3, 2);
        bits.insert(b"BitsPerComponent", 2);
        let out = apply(vec![0x6D, 0x50], &bits, &Limits::default()).unwrap();
        assert_eq!(out, vec![0x6E, 0xC0]);
    }

    #[test]
    fn test_bad_layout_is_an_error() {
        assert!(apply(vec![0], &params(12, 0, 1), &Limits::default()).is_err());
    }
}
