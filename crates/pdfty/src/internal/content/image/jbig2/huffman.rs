//! Huffman tables: the standard ones (ITU-T T.88, Annex B) and those a
//! stream defines.

use std::sync::LazyLock;

use super::super::bits::BitReader;
use super::super::work::{Failure, Fields};

// ========================================================================
// Constants
// ========================================================================

/// Marks the bits a value outside a table's ranges is written in.
const OPEN_BITS: u8 = 32;

/// The standard tables, B.1 to B.15.
static STANDARD: LazyLock<[Table; 15]> = LazyLock::new(|| {
    use Kind::{Below, OutOfBand, Range};
    let table = |lines: &[(Kind, i64, u32, u8)]| {
        let line = |&(kind, first, prefix, bits)| (Line { bits, first, kind }, prefix);
        Table::new(lines.iter().map(line))
    };
    [
        table(&[(Range, 0, 1, 4), (Range, 16, 2, 8), (Range, 272, 3, 16), (Range, 65808, 3, 32)]),
        table(&[
            (Range, 0, 1, 0),
            (Range, 1, 2, 0),
            (Range, 2, 3, 0),
            (Range, 3, 4, 3),
            (Range, 11, 5, 6),
            (Range, 75, 6, 32),
            (OutOfBand, 0, 6, 0),
        ]),
        table(&[
            (Range, -256, 8, 8),
            (Range, 0, 1, 0),
            (Range, 1, 2, 0),
            (Range, 2, 3, 0),
            (Range, 3, 4, 3),
            (Range, 11, 5, 6),
            (Below, -257, 8, 32),
            (Range, 75, 7, 32),
            (OutOfBand, 0, 6, 0),
        ]),
        table(&[
            (Range, 1, 1, 0),
            (Range, 2, 2, 0),
            (Range, 3, 3, 0),
            (Range, 4, 4, 3),
            (Range, 12, 5, 6),
            (Range, 76, 5, 32),
        ]),
        table(&[
            (Range, -255, 7, 8),
            (Range, 1, 1, 0),
            (Range, 2, 2, 0),
            (Range, 3, 3, 0),
            (Range, 4, 4, 3),
            (Range, 12, 5, 6),
            (Below, -256, 7, 32),
            (Range, 76, 6, 32),
        ]),
        table(&[
            (Range, -2048, 5, 10),
            (Range, -1024, 4, 9),
            (Range, -512, 4, 8),
            (Range, -256, 4, 7),
            (Range, -128, 5, 6),
            (Range, -64, 5, 5),
            (Range, -32, 4, 5),
            (Range, 0, 2, 7),
            (Range, 128, 3, 7),
            (Range, 256, 3, 8),
            (Range, 512, 4, 9),
            (Range, 1024, 4, 10),
            (Below, -2049, 6, 32),
            (Range, 2048, 6, 32),
        ]),
        table(&[
            (Range, -1024, 4, 9),
            (Range, -512, 3, 8),
            (Range, -256, 4, 7),
            (Range, -128, 5, 6),
            (Range, -64, 5, 5),
            (Range, -32, 4, 5),
            (Range, 0, 4, 5),
            (Range, 32, 5, 5),
            (Range, 64, 5, 6),
            (Range, 128, 4, 7),
            (Range, 256, 3, 8),
            (Range, 512, 3, 9),
            (Range, 1024, 3, 10),
            (Below, -1025, 5, 32),
            (Range, 2048, 5, 32),
        ]),
        table(&[
            (Range, -15, 8, 3),
            (Range, -7, 9, 1),
            (Range, -5, 8, 1),
            (Range, -3, 9, 0),
            (Range, -2, 7, 0),
            (Range, -1, 4, 0),
            (Range, 0, 2, 1),
            (Range, 2, 5, 0),
            (Range, 3, 6, 0),
            (Range, 4, 3, 4),
            (Range, 20, 6, 1),
            (Range, 22, 4, 4),
            (Range, 38, 4, 5),
            (Range, 70, 5, 6),
            (Range, 134, 5, 7),
            (Range, 262, 6, 7),
            (Range, 390, 7, 8),
            (Range, 646, 6, 10),
            (Below, -16, 9, 32),
            (Range, 1670, 9, 32),
            (OutOfBand, 0, 2, 0),
        ]),
        table(&[
            (Range, -31, 8, 4),
            (Range, -15, 9, 2),
            (Range, -11, 8, 2),
            (Range, -7, 9, 1),
            (Range, -5, 7, 1),
            (Range, -3, 4, 1),
            (Range, -1, 3, 1),
            (Range, 1, 3, 1),
            (Range, 3, 5, 1),
            (Range, 5, 6, 1),
            (Range, 7, 3, 5),
            (Range, 39, 6, 2),
            (Range, 43, 4, 5),
            (Range, 75, 4, 6),
            (Range, 139, 5, 7),
            (Range, 267, 5, 8),
            (Range, 523, 6, 8),
            (Range, 779, 7, 9),
            (Range, 1291, 6, 11),
            (Below, -32, 9, 32),
            (Range, 3339, 9, 32),
            (OutOfBand, 0, 2, 0),
        ]),
        table(&[
            (Range, -21, 7, 4),
            (Range, -5, 8, 0),
            (Range, -4, 7, 0),
            (Range, -3, 5, 0),
            (Range, -2, 2, 2),
            (Range, 2, 5, 0),
            (Range, 3, 6, 0),
            (Range, 4, 7, 0),
            (Range, 5, 8, 0),
            (Range, 6, 2, 6),
            (Range, 70, 5, 5),
            (Range, 102, 6, 5),
            (Range, 134, 6, 6),
            (Range, 198, 6, 7),
            (Range, 326, 6, 8),
            (Range, 582, 6, 9),
            (Range, 1094, 6, 10),
            (Range, 2118, 7, 11),
            (Below, -22, 8, 32),
            (Range, 4166, 8, 32),
            (OutOfBand, 0, 2, 0),
        ]),
        table(&[
            (Range, 1, 1, 0),
            (Range, 2, 2, 1),
            (Range, 4, 4, 0),
            (Range, 5, 4, 1),
            (Range, 7, 5, 1),
            (Range, 9, 5, 2),
            (Range, 13, 6, 2),
            (Range, 17, 7, 2),
            (Range, 21, 7, 3),
            (Range, 29, 7, 4),
            (Range, 45, 7, 5),
            (Range, 77, 7, 6),
            (Range, 141, 7, 32),
        ]),
        table(&[
            (Range, 1, 1, 0),
            (Range, 2, 2, 0),
            (Range, 3, 3, 1),
            (Range, 5, 5, 0),
            (Range, 6, 5, 1),
            (Range, 8, 6, 1),
            (Range, 10, 7, 0),
            (Range, 11, 7, 1),
            (Range, 13, 7, 2),
            (Range, 17, 7, 3),
            (Range, 25, 7, 4),
            (Range, 41, 8, 5),
            (Range, 73, 8, 32),
        ]),
        table(&[
            (Range, 1, 1, 0),
            (Range, 2, 3, 0),
            (Range, 3, 4, 0),
            (Range, 4, 5, 0),
            (Range, 5, 4, 1),
            (Range, 7, 3, 3),
            (Range, 15, 6, 1),
            (Range, 17, 6, 2),
            (Range, 21, 6, 3),
            (Range, 29, 6, 4),
            (Range, 45, 6, 5),
            (Range, 77, 7, 6),
            (Range, 141, 7, 32),
        ]),
        table(&[(Range, -2, 3, 0), (Range, -1, 3, 0), (Range, 0, 1, 0), (Range, 1, 3, 0), (Range, 2, 3, 0)]),
        table(&[
            (Range, -24, 7, 4),
            (Range, -8, 6, 2),
            (Range, -4, 5, 1),
            (Range, -2, 4, 0),
            (Range, -1, 3, 0),
            (Range, 0, 1, 0),
            (Range, 1, 3, 0),
            (Range, 2, 4, 0),
            (Range, 3, 5, 1),
            (Range, 5, 6, 2),
            (Range, 9, 7, 4),
            (Below, -25, 7, 32),
            (Range, 25, 7, 32),
        ]),
    ]
});

// ========================================================================
// Data Structures
// ========================================================================

/// A Huffman table.
#[derive(Clone, Debug)]
pub(super) struct Table {
    /// How many codes there are of each length, from 0 up; none of length 0.
    counts: Vec<u32>,
    /// The lines, by the order of their codes.
    lines: Vec<Line>,
}

/// What one code of a table stands for.
#[derive(Clone, Copy, Debug)]
struct Line {
    /// How many bits after the code add to `first`.
    bits: u8,
    first: i64,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The bits count down from the first value.
    Below,
    /// The code is no value, but ends a list.
    OutOfBand,
    /// The bits count up from the first value.
    Range,
}

// ========================================================================
// Table
// ========================================================================

impl Table {
    /// The table of `lines`, each with its code's length. The codes are
    /// given out in order, shorter ones first; a length of 0 has none.
    fn new(lines: impl Iterator<Item = (Line, u32)>) -> Self {
        let mut lines: Vec<(Line, u32)> = lines.filter(|&(_, len)| len > 0).collect();
        lines.sort_by_key(|&(_, len)| len);
        let mut counts = vec![0; lines.last().map_or(0, |&(_, len)| len as usize) + 1];
        for &(_, len) in &lines {
            counts[len as usize] += 1;
        }
        Self { counts, lines: lines.into_iter().map(|(line, _)| line).collect() }
    }

    /// The standard table B.`number`.
    pub(super) fn standard(number: usize) -> &'static Self {
        &STANDARD[number - 1]
    }

    /// Codes of these lengths for the numbers from 0 up.
    pub(super) fn from_lengths(lengths: impl Iterator<Item = u32>) -> Self {
        Self::new(lengths.zip(0..).map(|(len, first)| (Line { bits: 0, first, kind: Kind::Range }, len)))
    }

    /// Reads the data of a table segment.
    pub(super) fn read(data: &[u8]) -> Result<Self, Failure> {
        let mut fields = Fields(data);
        let flags = u32::from(fields.byte()?);
        let (low, high) = (i64::from(fields.signed_word()?), i64::from(fields.signed_word()?));
        let (prefix_bits, range_bits) = ((flags >> 1 & 7) + 1, (flags >> 4 & 7) + 1);
        let mut bits = BitReader::new(fields.0);
        let mut lines = Vec::new();
        let mut first = low;
        while first < high {
            let prefix = bits.read(prefix_bits);
            let range = bits.read(range_bits);
            if range >= OPEN_BITS.into() || bits.is_past_end() {
                return Err(Failure::Damaged("a bad line in a Huffman table"));
            }
            lines.push((Line { bits: range as u8, first, kind: Kind::Range }, prefix));
            first += 1 << range;
        }
        lines.push((Line { bits: OPEN_BITS, first: low - 1, kind: Kind::Below }, bits.read(prefix_bits)));
        lines.push((Line { bits: OPEN_BITS, first: high, kind: Kind::Range }, bits.read(prefix_bits)));
        if flags & 1 != 0 {
            lines.push((Line { bits: 0, first: 0, kind: Kind::OutOfBand }, bits.read(prefix_bits)));
        }
        Ok(Self::new(lines.into_iter()))
    }

    /// The next value in `bits`, or `None` for the out-of-band code.
    pub(super) fn decode(&self, bits: &mut BitReader<'_>) -> Result<Option<i64>, Failure> {
        const DAMAGED: Failure = Failure::Damaged("a bad Huffman code");
        // How far the code lies past the first of its length, and how many
        // lines have shorter ones.
        let (mut past, mut shorter) = (0_u32, 0_usize);
        for &count in &self.counts[1..] {
            past = past.checked_mul(2).ok_or(DAMAGED)? | bits.read(1);
            if past < count {
                let line = self.lines[shorter + past as usize];
                let offset = i64::from(bits.read(line.bits.into()));
                if bits.is_past_end() {
                    return Err(DAMAGED);
                }
                return Ok(match line.kind {
                    Kind::Below => Some(line.first - offset),
                    Kind::OutOfBand => None,
                    Kind::Range => Some(line.first + offset),
                });
            }
            past -= count;
            shorter += count as usize;
        }
        Err(DAMAGED)
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_standard_tables_use_every_code_and_every_value() {
        for (index, table) in STANDARD.iter().enumerate() {
            let used: f64 =
                table.counts.iter().zip(0..).map(|(&count, len)| f64::from(count) / f64::powi(2.0, len)).sum();
            assert!((used - 1.0).abs() < 1e-12, "B.{} uses {used} of its codes", index + 1);
            let mut ranges: Vec<Line> = table.lines.iter().filter(|line| line.kind == Kind::Range).copied().collect();
            ranges.sort_by_key(|line| line.first);
            for pair in ranges.windows(2) {
                assert_eq!(pair[0].first + (1 << pair[0].bits), pair[1].first, "B.{}", index + 1);
            }
            if let Some(below) = table.lines.iter().find(|line| line.kind == Kind::Below) {
                assert_eq!(below.first + 1, ranges[0].first, "B.{}", index + 1);
            }
        }
    }

    #[test]
    fn test_codes_go_by_length_then_order() {
        // B.1: 0 + 4 bits, 10 + 8 bits, 110 + 16 bits, 111 + 32 bits.
        let mut bits = BitReader::new(&[0b0010_1100, 0b0000_1000, 0]);
        let table = Table::standard(1);
        assert_eq!(table.decode(&mut bits).unwrap(), Some(5));
        assert_eq!(table.decode(&mut bits).unwrap(), Some(16 + 4));
        // What is left is cut short.
        bits.skip(8);
        assert!(table.decode(&mut bits).is_err());
    }
}
