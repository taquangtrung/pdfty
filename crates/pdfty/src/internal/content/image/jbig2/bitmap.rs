//! Bilevel bitmaps, and drawing one on another.

use super::super::work::{BYTE_WORK, Failure, Work};

// ========================================================================
// Constants
// ========================================================================

const WORD_BITS: u32 = u32::BITS;

// ========================================================================
// Data Structures
// ========================================================================

/// A bitmap: rows of words, the leftmost pixel in a word's highest bit. A
/// black pixel is 1. The bits past the width are 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Bitmap {
    pub(crate) height: u32,
    /// The words of one row.
    stride: usize,
    pub(crate) width: u32,
    words: Vec<u32>,
}

/// How a pixel drawn combines with the one under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operator {
    And,
    Or,
    Replace,
    Xnor,
    Xor,
}

// ========================================================================
// Operator
// ========================================================================

impl Operator {
    /// The operator a segment's flags number.
    pub(super) fn from_bits(bits: u8) -> Self {
        match bits {
            0 => Self::Or,
            1 => Self::And,
            2 => Self::Xor,
            3 => Self::Xnor,
            _ => Self::Replace,
        }
    }

    fn apply(self, under: u32, drawn: u32) -> u32 {
        match self {
            Self::And => under & drawn,
            Self::Or => under | drawn,
            Self::Replace => drawn,
            Self::Xnor => !(under ^ drawn),
            Self::Xor => under ^ drawn,
        }
    }
}

// ========================================================================
// Bitmap
// ========================================================================

impl Bitmap {
    /// A bitmap of one color, whose memory is taken out of `work`.
    pub(super) fn new(width: u32, height: u32, black: bool, work: &mut Work<'_>) -> Result<Self, Failure> {
        let mut bitmap = Self { height: 0, stride: width.div_ceil(WORD_BITS) as usize, width, words: Vec::new() };
        bitmap.grow(height, black, work)?;
        Ok(bitmap)
    }

    /// Adds rows of one color up to `height`.
    pub(super) fn grow(&mut self, height: u32, black: bool, work: &mut Work<'_>) -> Result<(), Failure> {
        if height <= self.height {
            return Ok(());
        }
        let bytes = self.stride as u64 * u64::from(WORD_BITS / u8::BITS) * BYTE_WORK;
        work.spend(bytes.saturating_mul(u64::from(height - self.height)))?;
        let len = usize::try_from(height).ok().and_then(|height| height.checked_mul(self.stride));
        self.words.resize(len.ok_or(Failure::Exhausted)?, if black { u32::MAX } else { 0 });
        for row in self.height..height {
            self.height = height;
            self.clear_padding(row);
        }
        self.height = height;
        Ok(())
    }

    /// Row `y`, or nothing outside the bitmap, whose pixels are white.
    pub(super) fn row(&self, y: i64) -> &[u32] {
        match usize::try_from(y) {
            Ok(y) if y < self.height as usize => &self.words[y * self.stride..][..self.stride],
            Ok(_) | Err(_) => &[],
        }
    }

    pub(super) fn row_mut(&mut self, y: u32) -> &mut [u32] {
        &mut self.words[y as usize * self.stride..][..self.stride]
    }

    /// Makes row `y` the same as the one above it; white, for the first.
    pub(super) fn copy_row_above(&mut self, y: u32) {
        let start = y as usize * self.stride;
        if let Some(above) = start.checked_sub(self.stride) {
            self.words.copy_within(above..start, start);
        }
    }

    pub(super) fn get(&self, x: i64, y: i64) -> u32 {
        bits_at(self.row(y), x) >> (WORD_BITS - 1)
    }

    /// Whites out the bits of row `y` past the width.
    pub(super) fn clear_padding(&mut self, y: u32) {
        let used = self.width % WORD_BITS;
        if used != 0
            && let Some(last) = self.row_mut(y).last_mut()
        {
            *last &= !(u32::MAX >> used);
        }
    }

    /// Fills row `y` from the packed bytes of one.
    pub(super) fn set_row_bytes(&mut self, y: u32, bytes: &[u8]) {
        for (word, chunk) in self.row_mut(y).iter_mut().zip(bytes.chunks(4)) {
            let mut padded = [0; 4];
            padded[..chunk.len()].copy_from_slice(chunk);
            *word = u32::from_be_bytes(padded);
        }
        self.clear_padding(y);
    }

    /// Blackens the pixels between each pair of `changes` of row `y`.
    pub(super) fn set_row_changes(&mut self, y: u32, changes: &[u32]) {
        let width = self.width;
        let row = self.row_mut(y);
        for pair in changes.chunks(2) {
            let start = pair[0].min(width);
            let end = pair.get(1).copied().unwrap_or(width).min(width);
            for (word, mask) in masks(start.into(), end.into()) {
                row[word] |= mask;
            }
        }
    }

    /// Draws `other` with its top left pixel at `x` and `y`.
    pub(super) fn draw(
        &mut self,
        other: &Self,
        x: i64,
        y: i64,
        operator: Operator,
        work: &mut Work<'_>,
    ) -> Result<(), Failure> {
        let (left, right) = (x.max(0), (x + i64::from(other.width)).min(self.width.into()));
        let (top, bottom) = (y.max(0), (y + i64::from(other.height)).min(self.height.into()));
        if left >= right || top >= bottom {
            return work.spend(1);
        }
        work.spend(((bottom - top) * ((right - left) / i64::from(WORD_BITS) + 2)).unsigned_abs())?;
        for to in top..bottom {
            let from = other.row(to - y);
            let row = self.row_mut(to.unsigned_abs() as u32);
            for (word, mask) in masks(left, right) {
                let drawn = bits_at(from, word as i64 * i64::from(WORD_BITS) - x);
                row[word] = row[word] & !mask | operator.apply(row[word], drawn) & mask;
            }
        }
        Ok(())
    }

    /// The columns from `x` on, `width` of them, as a bitmap.
    pub(super) fn columns(&self, x: u32, width: u32, work: &mut Work<'_>) -> Result<Self, Failure> {
        let mut columns = Self::new(width, self.height, false, work)?;
        columns.draw(self, -i64::from(x), 0, Operator::Replace, work)?;
        Ok(columns)
    }

    /// The rows as packed bytes, each starting on a byte.
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let row_len = self.width.div_ceil(u8::BITS) as usize;
        let mut bytes = Vec::with_capacity(row_len * self.height as usize);
        for y in 0..self.height {
            bytes.extend(self.row(y.into()).iter().flat_map(|word| word.to_be_bytes()).take(row_len));
        }
        bytes
    }
}

/// The 32 pixels of `row` from `x` on, the first in the highest bit; those
/// outside the row are white.
pub(super) fn bits_at(row: &[u32], x: i64) -> u32 {
    let word = x.div_euclid(WORD_BITS.into());
    let shift = x.rem_euclid(WORD_BITS.into()).unsigned_abs();
    let get = |index: i64| usize::try_from(index).ok().and_then(|index| row.get(index)).copied().unwrap_or(0);
    let pair = u64::from(get(word)) << WORD_BITS | u64::from(get(word + 1));
    (pair << shift >> WORD_BITS) as u32
}

/// The words that hold the pixels `start..end` of a row, and which bits of
/// each.
fn masks(start: i64, end: i64) -> impl Iterator<Item = (usize, u32)> {
    let bits = i64::from(WORD_BITS);
    let words = if start < end { start / bits..(end - 1) / bits + 1 } else { 0..0 };
    words.map(move |word| {
        let first = (start - word * bits).max(0).unsigned_abs() as u32;
        let last = (end - 1 - word * bits).min(bits - 1).unsigned_abs() as u32;
        (word as usize, u32::MAX >> first & u32::MAX << (WORD_BITS - 1 - last))
    })
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_drawing_combines_only_the_pixels_that_overlap() {
        let work = &mut Work::unlimited();
        let mut page = Bitmap::new(70, 3, true, work).unwrap();
        let square = Bitmap::new(40, 2, true, work).unwrap();
        // Off the left and top edges, and across a word.
        page.draw(&square, -5, -1, Operator::Xor, work).unwrap();
        page.draw(&square, 60, 1, Operator::Xor, work).unwrap();
        let row = |y: i64| (0..70).map(|x| page.get(x, y).to_string()).collect::<String>();
        assert_eq!(row(0), format!("{}{}", "0".repeat(35), "1".repeat(35)));
        assert_eq!(row(1), format!("{}{}", "1".repeat(60), "0".repeat(10)));
        // The padding stays white, so that bitmaps compare equal.
        assert_eq!(page.row(0)[2] << 6, 0);
    }

    #[test]
    fn test_changes_fill_the_runs_between_them() {
        let work = &mut Work::unlimited();
        let mut bitmap = Bitmap::new(40, 1, false, work).unwrap();
        bitmap.set_row_changes(0, &[2, 5, 30, 34, 39]);
        let black: Vec<i64> = (0..45).filter(|&x| bitmap.get(x, 0) == 1).collect();
        assert_eq!(black, [2, 3, 4, 30, 31, 32, 33, 39]);
    }
}
