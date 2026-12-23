//! Drawn pages as RGB pixels, their PPM files, and how far two differ.
//!
//! A page matches the reference when at most [`MATCH_SHARE`] of its pixels
//! differ by more than [`CHANNEL_TOLERANCE`] in any channel. The tolerance
//! absorbs anti-aliasing and rounding differences between rasterizers; the
//! share absorbs a glyph edge here and there. A missing glyph, a wrong
//! color or a misplaced object is well over both.

use anyhow::{Result, bail};

// ========================================================================
// Constants
// ========================================================================

/// How far a channel may differ, out of 255, before the pixel differs.
pub(crate) const CHANNEL_TOLERANCE: u8 = 64;

/// The largest share of differing pixels a matching page may have.
pub(crate) const MATCH_SHARE: f64 = 0.01;

/// Pages whose sizes differ by more pixels than this never match.
const SIZE_SLACK: u32 = 2;

const RGB: usize = 3;
const RGBA: usize = 4;
const PPM_MAX_VALUE: u32 = 255;

// ========================================================================
// Data Structures
// ========================================================================

/// A drawn page: rows top to bottom, three bytes per pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bitmap {
    pub(crate) height: u32,
    pub(crate) rgb: Vec<u8>,
    pub(crate) width: u32,
}

/// A bitmap's size in pixels: the grid a page was drawn on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PixelSize {
    pub(crate) height: u32,
    pub(crate) width: u32,
}

// ========================================================================
// Bitmap
// ========================================================================

impl Bitmap {
    /// The grid the page was drawn on.
    pub(crate) fn pixel_size(&self) -> PixelSize {
        PixelSize::new(self.width, self.height)
    }

    /// Keeps the color of opaque RGBA pixels, dropping alpha.
    pub(crate) fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Self {
        let rgb = rgba.as_chunks::<RGBA>().0.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
        Self { height, rgb, width }
    }

    /// The page as a binary PPM (P6) file.
    pub(crate) fn to_ppm(&self) -> Vec<u8> {
        let mut out = format!("P6\n{} {}\n{PPM_MAX_VALUE}\n", self.width, self.height).into_bytes();
        out.extend_from_slice(&self.rgb);
        out
    }

    /// Reads a binary PPM (P6) file with 8-bit channels, as `mutool draw`
    /// writes it.
    pub(crate) fn from_ppm(data: &[u8]) -> Result<Self> {
        let mut fields = Vec::new();
        let mut at = 0;
        while fields.len() < 4 {
            while data.get(at).is_some_and(u8::is_ascii_whitespace) {
                at += 1;
            }
            if data.get(at) == Some(&b'#') {
                while data.get(at).is_some_and(|&byte| byte != b'\n') {
                    at += 1;
                }
                continue;
            }
            let start = at;
            while data.get(at).is_some_and(|byte| !byte.is_ascii_whitespace()) {
                at += 1;
            }
            if start == at {
                bail!("the PPM header is cut off");
            }
            fields.push(String::from_utf8_lossy(&data[start..at]).into_owned());
        }
        // One white-space byte ends the header.
        at += 1;
        let number = |index: usize| fields[index].parse::<u32>();
        if fields[0] != "P6" || number(3)? != PPM_MAX_VALUE {
            bail!("not an 8-bit binary PPM");
        }
        let (width, height) = (number(1)?, number(2)?);
        let len = usize::try_from(u64::from(width) * u64::from(height))? * RGB;
        let Some(rgb) = data.get(at..at + len) else { bail!("the PPM data is cut off") };
        Ok(Self { height, rgb: rgb.to_vec(), width })
    }

    /// The share of pixels that differ from `reference`, over the area both
    /// cover; 1 if their sizes are too far apart to compare.
    pub(crate) fn differing_share(&self, reference: &Self) -> f64 {
        if self.width.abs_diff(reference.width) > SIZE_SLACK || self.height.abs_diff(reference.height) > SIZE_SLACK {
            return 1.0;
        }
        let (width, height) = (self.width.min(reference.width), self.height.min(reference.height));
        if width == 0 || height == 0 {
            return 1.0;
        }
        let row_len = (width as usize) * RGB;
        let row = |bitmap: &'_ Self, y: u32| -> std::ops::Range<usize> {
            let start = (y as usize) * (bitmap.width as usize) * RGB;
            start..start + row_len
        };
        let differing: usize = (0..height)
            .map(|y| {
                self.rgb[row(self, y)]
                    .as_chunks::<RGB>()
                    .0
                    .iter()
                    .zip(reference.rgb[row(reference, y)].as_chunks::<RGB>().0)
                    .filter(|(ours, theirs)| ours.iter().zip(*theirs).any(|(a, b)| a.abs_diff(*b) > CHANNEL_TOLERANCE))
                    .count()
            })
            .sum();
        #[expect(clippy::cast_precision_loss, reason = "a share of pixels")]
        let share = differing as f64 / (f64::from(width) * f64::from(height));
        share
    }
}

// ========================================================================
// PixelSize
// ========================================================================

impl PixelSize {
    /// A grid of `width` by `height` pixels.
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self { height, width }
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: u32, height: u32, value: u8) -> Bitmap {
        Bitmap { height, rgb: vec![value; (width * height) as usize * RGB], width }
    }

    #[test]
    fn test_ppm_round_trips_with_a_comment() {
        let bitmap = Bitmap { height: 1, rgb: vec![1, 2, 3, 4, 5, 6], width: 2 };
        assert_eq!(Bitmap::from_ppm(&bitmap.to_ppm()).unwrap(), bitmap);
        assert_eq!(Bitmap::from_ppm(b"P6\n# by mutool\n2 1\n255\n\x01\x02\x03\x04\x05\x06").unwrap(), bitmap);
    }

    #[test]
    fn test_differing_share_counts_only_big_differences() {
        let mut ours = solid(10, 10, 200);
        ours.rgb[0] = 0;
        ours.rgb[RGB] = 200 - CHANNEL_TOLERANCE;
        assert!((ours.differing_share(&solid(10, 10, 200)) - 0.01).abs() < 1e-9);
    }

    #[test]
    fn test_sizes_one_pixel_apart_are_compared() {
        assert!(solid(11, 10, 9).differing_share(&solid(10, 10, 9)) < f64::EPSILON);
        assert!((solid(20, 10, 9).differing_share(&solid(10, 10, 9)) - 1.0).abs() < f64::EPSILON);
    }
}
