//! CCITT fax decoding: Group 3 (ITU-T T.4), one- and two-dimensional, and
//! Group 4 (ITU-T T.6), which JBIG2 calls MMR.
//!
//! A row comes out as its changes: where it turns from white to black and
//! back, from the left, starting white.

use std::sync::LazyLock;

use super::bits::BitReader;

// ========================================================================
// Constants
// ========================================================================

/// The codes of white runs of 0 to 63 pixels.
const WHITE_TERMINATING: [&str; 64] = [
    "00110101", "000111", "0111", "1000", "1011", "1100", "1110", "1111", "10011", "10100", "00111", "01000", "001000",
    "000011", "110100", "110101", "101010", "101011", "0100111", "0001100", "0001000", "0010111", "0000011", "0000100",
    "0101000", "0101011", "0010011", "0100100", "0011000", "00000010", "00000011", "00011010", "00011011", "00010010",
    "00010011", "00010100", "00010101", "00010110", "00010111", "00101000", "00101001", "00101010", "00101011",
    "00101100", "00101101", "00000100", "00000101", "00001010", "00001011", "01010010", "01010011", "01010100",
    "01010101", "00100100", "00100101", "01011000", "01011001", "01011010", "01011011", "01001010", "01001011",
    "00110010", "00110011", "00110100",
];

/// The codes of white runs of 64 to 1728 pixels, in steps of 64.
const WHITE_MAKEUP: [&str; 27] = [
    "11011",
    "10010",
    "010111",
    "0110111",
    "00110110",
    "00110111",
    "01100100",
    "01100101",
    "01101000",
    "01100111",
    "011001100",
    "011001101",
    "011010010",
    "011010011",
    "011010100",
    "011010101",
    "011010110",
    "011010111",
    "011011000",
    "011011001",
    "011011010",
    "011011011",
    "010011000",
    "010011001",
    "010011010",
    "011000",
    "010011011",
];

/// The codes of black runs of 0 to 63 pixels.
const BLACK_TERMINATING: [&str; 64] = [
    "0000110111",
    "010",
    "11",
    "10",
    "011",
    "0011",
    "0010",
    "00011",
    "000101",
    "000100",
    "0000100",
    "0000101",
    "0000111",
    "00000100",
    "00000111",
    "000011000",
    "0000010111",
    "0000011000",
    "0000001000",
    "00001100111",
    "00001101000",
    "00001101100",
    "00000110111",
    "00000101000",
    "00000010111",
    "00000011000",
    "000011001010",
    "000011001011",
    "000011001100",
    "000011001101",
    "000001101000",
    "000001101001",
    "000001101010",
    "000001101011",
    "000011010010",
    "000011010011",
    "000011010100",
    "000011010101",
    "000011010110",
    "000011010111",
    "000001101100",
    "000001101101",
    "000011011010",
    "000011011011",
    "000001010100",
    "000001010101",
    "000001010110",
    "000001010111",
    "000001100100",
    "000001100101",
    "000001010010",
    "000001010011",
    "000000100100",
    "000000110111",
    "000000111000",
    "000000100111",
    "000000101000",
    "000001011000",
    "000001011001",
    "000000101011",
    "000000101100",
    "000001011010",
    "000001100110",
    "000001100111",
];

/// The codes of black runs of 64 to 1728 pixels, in steps of 64.
const BLACK_MAKEUP: [&str; 27] = [
    "0000001111",
    "000011001000",
    "000011001001",
    "000001011011",
    "000000110011",
    "000000110100",
    "000000110101",
    "0000001101100",
    "0000001101101",
    "0000001001010",
    "0000001001011",
    "0000001001100",
    "0000001001101",
    "0000001110010",
    "0000001110011",
    "0000001110100",
    "0000001110101",
    "0000001110110",
    "0000001110111",
    "0000001010010",
    "0000001010011",
    "0000001010100",
    "0000001010101",
    "0000001011010",
    "0000001011011",
    "0000001100100",
    "0000001100101",
];

/// The codes of runs of 1792 to 2560 pixels of either color, in steps of
/// 64.
const LONG_MAKEUP: [&str; 13] = [
    "00000001000",
    "00000001100",
    "00000001101",
    "000000010010",
    "000000010011",
    "000000010100",
    "000000010101",
    "000000010110",
    "000000010111",
    "000000011100",
    "000000011101",
    "000000011110",
    "000000011111",
];

/// The longest run code, in bits.
const MAX_RUN_BITS: u32 = 13;

/// The step between the runs of makeup codes: a run this long or longer is
/// followed by another code of the same color.
const MAKEUP_STEP: u16 = 64;

/// The longest code of a two-dimensional mode, in bits.
const MAX_MODE_BITS: u32 = 7;

/// An end-of-line code: eleven zeros, or more as fill, and a one.
const EOL_BITS: u32 = 12;
const EOL: u32 = 1;

// ========================================================================
// Data Structures
// ========================================================================

/// How a fax is coded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Coding {
    /// Group 3, every row by itself.
    Group3OneD,
    /// Group 3, a bit before each row saying whether it is coded by itself
    /// or by the row above.
    Group3TwoD,
    /// Group 4: every row by the row above.
    Group4,
}

/// What a fax's bits do not say.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fax {
    pub(crate) coding: Coding,
    pub(crate) columns: u32,
    /// Whether each row starts on a byte.
    pub(crate) rows_on_bytes: bool,
    /// The most rows there are.
    pub(crate) rows: u32,
}

/// The code of a run: its length and how many bits it takes, 0 if there is
/// no such code.
#[derive(Clone, Copy, Debug, Default)]
struct RunCode {
    bits: u8,
    run: u16,
}

/// How a two-dimensional row goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Two runs follow.
    Horizontal,
    /// The color goes on past the next run of the row above.
    Pass,
    /// The color changes this far to the right of where it does above.
    Vertical(i8),
}

/// How reading a row ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowEnd {
    /// At a code that is none, or past the data.
    Damaged,
    Whole,
}

/// A row's changes so far.
struct Row<'a> {
    changes: &'a mut Vec<u32>,
    columns: u32,
    /// Where the next run starts.
    position: u32,
}

// ========================================================================
// Decoding
// ========================================================================

impl Fax {
    /// Decodes `data`, giving each row's changes to `push_row`, and says how
    /// many bytes the fax took. A damaged row is given as far as it was
    /// read; Group 3 goes on from the next end-of-line code, and Group 4,
    /// whose rows build on each other, stops.
    pub(crate) fn decode(&self, data: &[u8], mut push_row: impl FnMut(&[u32])) -> usize {
        let mut bits = BitReader::new(data);
        // The row above the first is white.
        let (mut above, mut changes) = (Vec::new(), Vec::new());
        // Whether the rows start with end-of-line codes.
        let mut has_eols = false;
        for _ in 0..self.rows {
            let Some(by_itself) = self.start_row(&mut bits, &mut has_eols) else { break };
            changes.clear();
            let mut row = Row { changes: &mut changes, columns: self.columns, position: 0 };
            let end = if by_itself { row.read_runs(&mut bits) } else { row.read_modes(&mut bits, &above) };
            let is_last = end == RowEnd::Damaged && (self.coding == Coding::Group4 || !find_eol(&mut bits));
            if is_last && changes.is_empty() {
                break;
            }
            if end == RowEnd::Damaged && !changes.len().is_multiple_of(2) {
                // What was not read is white.
                changes.pop();
            }
            push_row(&changes);
            std::mem::swap(&mut above, &mut changes);
            if is_last {
                break;
            }
        }
        if self.coding == Coding::Group4 && bits.peek(EOL_BITS * 2) == EOL << EOL_BITS | EOL {
            bits.skip(EOL_BITS * 2);
        }
        bits.bytes_read()
    }

    /// Moves to the start of the next row's codes, and says whether the row
    /// is coded by itself; `None` at the end of the fax.
    fn start_row(&self, bits: &mut BitReader<'_>, has_eols: &mut bool) -> Option<bool> {
        let mut ended = false;
        if self.rows_on_bytes {
            // An end-of-line code that ends on a byte starts before the
            // byte the next row does. Any other is that row's own zeros,
            // after those that fill the last one's byte.
            let mut ahead = bits.clone();
            ended = skip_eol(&mut ahead) && ahead.is_on_byte();
            if ended {
                *bits = ahead;
            }
            bits.align();
        }
        ended |= !ended && skip_eol(bits);
        if *has_eols && !ended && self.coding != Coding::Group4 {
            // The row before took too few or too many bits.
            let mut ahead = bits.clone();
            if find_eol(&mut ahead) {
                *bits = ahead;
                ended = skip_eol(bits);
            }
        }
        *has_eols |= ended;
        if bits.is_at_end() {
            return None;
        }
        let by_itself = match self.coding {
            Coding::Group3OneD => true,
            Coding::Group3TwoD => bits.read(1) == 1,
            Coding::Group4 => false,
        };
        // Two end-of-line codes in a row end the fax.
        if ended && bits.peek(EOL_BITS) == EOL {
            bits.skip(EOL_BITS);
            return None;
        }
        Some(by_itself)
    }
}

/// Skips an end-of-line code, with its fill, if one comes next.
fn skip_eol(bits: &mut BitReader<'_>) -> bool {
    if bits.peek(EOL_BITS - 1) != 0 {
        return false;
    }
    let mut ahead = bits.clone();
    ahead.skip(EOL_BITS - 1);
    while ahead.peek(BitReader::MAX_BITS) == 0 && !ahead.is_at_end() {
        ahead.skip(BitReader::MAX_BITS);
    }
    ahead.skip(ahead.peek(BitReader::MAX_BITS).leading_zeros() + 1);
    if ahead.is_past_end() {
        return false;
    }
    *bits = ahead;
    true
}

/// Moves to the next end-of-line code, if there is one.
fn find_eol(bits: &mut BitReader<'_>) -> bool {
    while !bits.is_at_end() {
        let next = bits.peek(EOL_BITS - 1);
        if next == 0 {
            // Zeros to the end of the data only fill its last byte.
            return skip_eol(&mut bits.clone());
        }
        // No code starts at or before the last one bit seen.
        bits.skip(EOL_BITS - 1 - next.trailing_zeros());
    }
    false
}

// ========================================================================
// Row
// ========================================================================

impl Row<'_> {
    /// Reads runs of each color in turn to the end of the row.
    fn read_runs(&mut self, bits: &mut BitReader<'_>) -> RowEnd {
        let mut black = false;
        while self.position < self.columns {
            let Some(run) = read_run(bits, black) else { return RowEnd::Damaged };
            self.change_at(self.position.saturating_add(run));
            black = !black;
        }
        RowEnd::Whole
    }

    /// Reads a row coded by the changes of the row `above`.
    fn read_modes(&mut self, bits: &mut BitReader<'_>, above: &[u32]) -> RowEnd {
        let mut black = false;
        // The first change above that may matter yet.
        let mut next = 0;
        while self.position < self.columns {
            // The change above to the right of the row's place, and to the
            // other color; at the start of the row, even after runs of no
            // pixels, one at its first pixel counts. Changes to black have
            // even indices, so the last step may have passed one that
            // matters now.
            let start = self.position == 0 && self.changes.is_empty();
            next = usize::saturating_sub(next, 2);
            while above.get(next).is_some_and(|&change| change < self.position || change == self.position && !start) {
                next += 1;
            }
            if next % 2 != usize::from(black) {
                next += 1;
            }
            let change = above.get(next).copied().unwrap_or(self.columns);
            match read_mode(bits) {
                Some(Mode::Horizontal) => {
                    for color in [black, !black] {
                        let Some(run) = read_run(bits, color) else { return RowEnd::Damaged };
                        self.change_at(self.position.saturating_add(run));
                    }
                }
                Some(Mode::Pass) => self.position = above.get(next + 1).copied().unwrap_or(self.columns),
                Some(Mode::Vertical(offset)) => {
                    let change = change.saturating_add_signed(offset.into());
                    if change < self.position {
                        return RowEnd::Damaged;
                    }
                    self.change_at(change);
                    black = !black;
                }
                None => return RowEnd::Damaged,
            }
        }
        RowEnd::Whole
    }

    /// The color changes at `position`. A change where the last one was
    /// undoes it, as no pixel lies between them.
    fn change_at(&mut self, position: u32) {
        self.position = position.min(self.columns);
        if self.changes.last() == Some(&self.position) {
            self.changes.pop();
        } else {
            self.changes.push(self.position);
        }
    }
}

// ========================================================================
// Codes
// ========================================================================

fn read_mode(bits: &mut BitReader<'_>) -> Option<Mode> {
    let next = bits.peek(MAX_MODE_BITS);
    let (mode, len) = match next {
        0b100_0000.. => (Mode::Vertical(0), 1),
        0b011_0000.. => (Mode::Vertical(1), 3),
        0b010_0000.. => (Mode::Vertical(-1), 3),
        0b001_0000.. => (Mode::Horizontal, 3),
        0b000_1000.. => (Mode::Pass, 4),
        0b000_0110.. => (Mode::Vertical(2), 6),
        0b000_0100.. => (Mode::Vertical(-2), 6),
        0b000_0011 => (Mode::Vertical(3), 7),
        0b000_0010 => (Mode::Vertical(-3), 7),
        _ => return None,
    };
    bits.skip(len);
    (!bits.is_past_end()).then_some(mode)
}

/// The length of the next run, of black or white pixels: any makeup codes,
/// then a terminating one.
fn read_run(bits: &mut BitReader<'_>, black: bool) -> Option<u32> {
    static TABLES: LazyLock<[Vec<RunCode>; 2]> =
        LazyLock::new(|| [run_table(&WHITE_TERMINATING, &WHITE_MAKEUP), run_table(&BLACK_TERMINATING, &BLACK_MAKEUP)]);
    let table = &TABLES[usize::from(black)];
    let mut total = 0_u32;
    loop {
        let code = table[bits.peek(MAX_RUN_BITS) as usize];
        if code.bits == 0 {
            return None;
        }
        bits.skip(code.bits.into());
        if bits.is_past_end() {
            return None;
        }
        total = total.saturating_add(code.run.into());
        if code.run < MAKEUP_STEP {
            return Some(total);
        }
    }
}

/// The run codes of a color, by the next [`MAX_RUN_BITS`] bits.
fn run_table(terminating: &[&str], makeup: &[&str]) -> Vec<RunCode> {
    let mut table = vec![RunCode::default(); 1 << MAX_RUN_BITS];
    let makeup = makeup.iter().chain(&LONG_MAKEUP).zip((MAKEUP_STEP..).step_by(MAKEUP_STEP.into()));
    for (code, run) in terminating.iter().zip(0..).chain(makeup) {
        let value = code.bytes().fold(0, |value, digit| value << 1 | usize::from(digit == b'1'));
        let spare = MAX_RUN_BITS as usize - code.len();
        #[expect(clippy::cast_possible_truncation, reason = "a code of at most 13 bits")]
        table[value << spare..(value + 1) << spare].fill(RunCode { bits: code.len() as u8, run });
    }
    table
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of `code`, zeros and ones with spaces between codes.
    fn rows(coding: Coding, columns: u32, code: &str) -> Vec<Vec<u32>> {
        let digits: Vec<u8> = code.bytes().filter(|byte| *byte != b' ').map(|byte| byte - b'0').collect();
        let data: Vec<u8> = digits
            .chunks(8)
            .map(|chunk| chunk.iter().enumerate().fold(0, |byte, (index, bit)| byte | bit << (7 - index)))
            .collect();
        let mut rows = Vec::new();
        Fax { coding, columns, rows: 10, rows_on_bytes: false }.decode(&data, |row| rows.push(row.to_vec()));
        rows
    }

    #[test]
    fn test_no_run_code_starts_another() {
        for (terminating, makeup) in [(&WHITE_TERMINATING, &WHITE_MAKEUP), (&BLACK_TERMINATING, &BLACK_MAKEUP)] {
            let codes: Vec<&str> = terminating.iter().chain(makeup).chain(&LONG_MAKEUP).copied().collect();
            for (index, code) in codes.iter().enumerate() {
                let clash =
                    codes.iter().enumerate().find(|(other, longer)| *other != index && longer.starts_with(code));
                assert_eq!(clash, None, "{code} starts another code");
            }
        }
    }

    #[test]
    fn test_group4_rows_follow_the_row_above() {
        // Two white, three black; then the black one to the left at its
        // start and one to the right at its end; then a row that passes it.
        let code = "001 0111 10 1  010 011 1  0001 1  000000000001 000000000001";
        assert_eq!(rows(Coding::Group4, 8, code), [vec![2, 5, 8], vec![1, 6, 8], vec![8]].map(|row| row[..].to_vec()));
    }

    #[test]
    fn test_group3_goes_on_after_a_damaged_row() {
        // Four white and four black; a code that is none, which leaves the
        // row white; eight black.
        let eol = "000000000001";
        let code = format!("{eol} 1011 011 {eol} 1011 000000001 {eol} 00110101 000101 {eol}{eol}{eol}");
        assert_eq!(rows(Coding::Group3OneD, 8, &code), [vec![4, 8], vec![], vec![0, 8]]);
    }

    #[test]
    fn test_a_run_of_no_pixels_makes_no_change() {
        // Three white, no black, five white: one white row.
        assert_eq!(rows(Coding::Group3OneD, 8, "1000 0000110111 1100"), [vec![8]]);
    }
}
