//! Code-blocks (ITU-T T.800, Annex D): small rectangles of coefficients,
//! coded a bit plane at a time in three passes, each decision by what is
//! known of its neighbors.

use super::super::mq::{Context, MqDecoder};
use super::codestream::BlockStyle;

// ========================================================================
// Constants
// ========================================================================

/// The rows that are gone through together, column by column.
const STRIPE: usize = 4;

// The places of the contexts, by what they are for.
const SIGN_CONTEXTS: usize = 9;
const REFINE_CONTEXTS: usize = 14;
const RUN_CONTEXT: usize = 17;
const PLAIN_CONTEXT: usize = 18;
const CONTEXTS: usize = 19;

/// The contexts at the start: the estimates of three are given.
const START_CONTEXTS: [Context; CONTEXTS] = {
    let mut contexts = [Context::at(0); CONTEXTS];
    contexts[0] = Context::at(4);
    contexts[RUN_CONTEXT] = Context::at(3);
    contexts[PLAIN_CONTEXT] = Context::at(46);
    contexts
};

/// The passes before the first ones written as plain bits, if any are.
const CODED_PASSES: u32 = 10;

/// The most planes a coefficient has here, so that it, the half after its
/// last plane and its sign fit 32 bits.
pub(super) const MAX_PLANES: u32 = 30;

/// A coefficient's sign.
const SIGN: u32 = 1 << 31;

// What is known around the four pixels of a stripe's column, in one word.
// The lowest 18 bits say which of these pixels have a one bit so far: the
// row above the four, the four, and the row below, each as the pixel to
// the left, the one in the column and the one to the right.
const COLUMN_SIGNIFICANT: u32 = 0b010_010_010_010 << 3;
const ALL_SIGNIFICANT: u32 = (1 << 18) - 1;
/// Whether the column's pixels, from the row above to the one below, are
/// negative: the first of six bits.
const NEGATIVE: u32 = 18;
/// Whether each of the four has been refined: the first of four bits.
const REFINED: u32 = 24;
/// Whether each of the four was coded in this plane already.
const VISITED: u32 = 28;
const ALL_VISITED: u32 = 0xF << VISITED;

/// The eight neighbors of a stripe's first pixel, by row; those of the
/// others are three bits up each.
const NEIGHBORS: u32 = 0b111_101_111;

/// The context of a pixel's first one bit by its neighbors, for bands with
/// low rows, with only low columns, and with neither.
const SIGNIFICANCE: [[u8; 512]; 3] =
    [significance_contexts(Band::LowColumns), significance_contexts(Band::LowRows), significance_contexts(Band::High)];

/// The context of a sign, and whether it is coded inverted (the highest
/// bit), by the four nearest neighbors: whether each has a one bit, above
/// whether it is negative, from the one above over left and right to below.
const SIGNS: [u8; 256] = sign_contexts();

// ========================================================================
// Data Structures
// ========================================================================

/// Which band a code-block is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Band {
    /// High in both directions.
    High = 2,
    /// Low across, and so at the lowest resolution in both directions.
    LowColumns = 0,
    /// High across and low down.
    LowRows = 1,
}

/// A run of passes coded as one, with their data.
#[derive(Clone, Copy, Debug)]
pub(super) struct Segment<'a> {
    pub(super) data: &'a [u8],
    /// Whether the data is cut short.
    pub(super) is_cut: bool,
    pub(super) passes: u32,
}

/// Decodes code-blocks, one after another.
pub(super) struct BlockDecoder {
    contexts: [Context; CONTEXTS],
    /// The magnitudes, twice over with half a unit of the last plane read,
    /// below the sign.
    values: Vec<u32>,
    /// What is known around each stripe's columns, with a margin.
    known: Vec<u32>,
    height: usize,
    is_causal: bool,
    width: usize,
}

/// Bits written plainly, with a zero after each byte of ones.
struct PlainBits<'a> {
    data: &'a [u8],
    /// The bits left of the last byte.
    left: u32,
    last: u8,
}

/// Where a pass gets its decisions.
trait Decisions {
    /// Whether a pixel has its first one bit in this plane.
    fn significance(&mut self, contexts: &mut [Context; CONTEXTS], context: u8) -> bool;
    fn refinement(&mut self, contexts: &mut [Context; CONTEXTS], context: usize) -> bool;
    /// Whether a pixel is negative, by the entry of [`SIGNS`].
    fn sign(&mut self, contexts: &mut [Context; CONTEXTS], entry: u8) -> bool;
}

// ========================================================================
// Contexts
// ========================================================================

const fn significance_contexts(band: Band) -> [u8; 512] {
    let mut contexts = [0; 512];
    let mut around = 0;
    while around < contexts.len() {
        let across = (around >> 3 & 1) + (around >> 5 & 1);
        let down = (around >> 1 & 1) + (around >> 7 & 1);
        let corners = (around & 1) + (around >> 2 & 1) + (around >> 6 & 1) + (around >> 8 & 1);
        contexts[around] = match band {
            Band::LowColumns => low_context(across, down, corners),
            Band::LowRows => low_context(down, across, corners),
            Band::High => match (corners, across + down) {
                (0, 0) => 0,
                (0, 1) => 1,
                (0, _) => 2,
                (1, 0) => 3,
                (1, 1) => 4,
                (1, _) => 5,
                (2, 0) => 6,
                (2, _) => 7,
                (_, _) => 8,
            },
        };
        around += 1;
    }
    contexts
}

/// The context by how many neighbors have a one bit along the direction the
/// band is low in, the other one, and at the corners.
const fn low_context(along: usize, other: usize, corners: usize) -> u8 {
    match (along, other, corners) {
        (0, 0, 0) => 0,
        (0, 0, 1) => 1,
        (0, 0, _) => 2,
        (0, 1, _) => 3,
        (0, _, _) => 4,
        (1, 0, 0) => 5,
        (1, 0, _) => 6,
        (1, _, _) => 7,
        (_, _, _) => 8,
    }
}

const fn sign_contexts() -> [u8; 256] {
    let mut contexts = [0; 256];
    let mut around = 0;
    while around < contexts.len() {
        let down = sign_of_pair(around, around >> 6);
        let across = sign_of_pair(around >> 2, around >> 4);
        let (context, is_inverted) = match (across, down) {
            (1, 1) => (4, false),
            (1, 0) => (3, false),
            (1, _) => (2, false),
            (0, 1) => (1, false),
            (0, 0) => (0, false),
            (0, _) => (1, true),
            (_, 1) => (2, true),
            (_, 0) => (3, true),
            (_, _) => (4, true),
        };
        contexts[around] = context | if is_inverted { 0x80 } else { 0 };
        around += 1;
    }
    contexts
}

/// Which sign two opposite neighbors have on the whole: 1, 0 or -1.
const fn sign_of_pair(one: usize, other: usize) -> i32 {
    const fn sign(bits: usize) -> i32 {
        match bits & 3 {
            2 => 1,
            3 => -1,
            _ => 0,
        }
    }
    let sum = sign(one) + sign(other);
    if sum > 1 {
        1
    } else if sum < -1 {
        -1
    } else {
        sum
    }
}

// ========================================================================
// BlockDecoder
// ========================================================================

impl BlockDecoder {
    pub(super) fn new() -> Self {
        Self { contexts: START_CONTEXTS, values: Vec::new(), known: Vec::new(), height: 0, is_causal: false, width: 0 }
    }

    /// Decodes a block of `planes` bit planes, at most [`MAX_PLANES`], and
    /// gives its coefficients by row: each twice its magnitude, with half a
    /// unit of its last plane read, below its sign in the highest bit.
    pub(super) fn decode<'a>(
        &mut self,
        [width, height]: [usize; 2],
        band: Band,
        style: BlockStyle,
        planes: u32,
        segments: impl Iterator<Item = Segment<'a>>,
    ) -> &[u32] {
        (self.width, self.height, self.is_causal) = (width, height, style.is_causal());
        self.values.clear();
        self.values.resize(width * height, 0);
        self.known.clear();
        self.known.resize((width + 2) * (height.div_ceil(STRIPE) + 2), 0);
        self.contexts = START_CONTEXTS;
        let table = &SIGNIFICANCE[band as usize];
        // The first pass is the last of its plane's three.
        let mut pass = 2;
        for segment in segments {
            let is_plain = style.has_plain_passes() && pass >= CODED_PASSES + 2 && pass % 3 != 2;
            let mut coded = MqDecoder::new(if is_plain { &[] } else { segment.data });
            let mut plain = PlainBits { data: segment.data, last: 0, left: 0 };
            for _ in 0..segment.passes {
                let Some(plane) = planes.checked_sub(pass / 3 + 1) else { return &self.values };
                let before = segment.is_cut.then(|| self.values.clone());
                match (pass % 3, is_plain) {
                    (0, false) => self.find_significant(&mut coded, table, plane),
                    (0, true) => self.find_significant(&mut plain, table, plane),
                    (1, false) => self.refine(&mut coded, plane),
                    (1, true) => self.refine(&mut plain, plane),
                    (..) => {
                        self.clean_up(&mut coded, table, plane);
                        if style.has_marks() {
                            for _ in 0..4 {
                                coded.decode(&mut self.contexts[PLAIN_CONTEXT]);
                            }
                        }
                    }
                }
                // What a pass reads past its data is noise.
                let is_at_end = if is_plain { plain.data.is_empty() } else { coded.is_at_end() };
                if let Some(before) = before.filter(|_| is_at_end) {
                    self.values = before;
                    return &self.values;
                }
                if style.resets_contexts() {
                    self.contexts = START_CONTEXTS;
                }
                pass += 1;
            }
        }
        &self.values
    }

    /// The first pass of a plane: pixels without a one bit yet that have
    /// neighbors with one.
    fn find_significant(&mut self, decisions: &mut impl Decisions, table: &[u8; 512], plane: u32) {
        let row_len = self.width + 2;
        for (stripe, y) in (0..self.height).step_by(STRIPE).enumerate() {
            let rows = (self.height - y).min(STRIPE);
            for x in 0..self.width {
                let at = (stripe + 1) * row_len + x + 1;
                if self.known[at] & ALL_SIGNIFICANT == 0 {
                    continue;
                }
                for row in 0..rows {
                    let around = self.known[at] >> (row * 3);
                    if around & NEIGHBORS == 0 || around & 1 << 4 != 0 {
                        continue;
                    }
                    let context = table[(around & NEIGHBORS) as usize];
                    if decisions.significance(&mut self.contexts, context) {
                        self.start_pixel(decisions, at, (y + row) * self.width + x, row, plane);
                    }
                    self.known[at] |= 1 << (VISITED + row as u32);
                }
            }
        }
    }

    /// The second pass: one more bit of the pixels that had one before this
    /// plane.
    fn refine(&mut self, decisions: &mut impl Decisions, plane: u32) {
        let row_len = self.width + 2;
        let half = 1_u32 << plane;
        for (stripe, y) in (0..self.height).step_by(STRIPE).enumerate() {
            let rows = (self.height - y).min(STRIPE);
            let line = &mut self.known[(stripe + 1) * row_len + 1..][..self.width];
            for (x, known) in line.iter_mut().enumerate() {
                if *known & COLUMN_SIGNIFICANT == 0 {
                    continue;
                }
                for row in 0..rows {
                    let around = *known >> (row * 3);
                    if around & 1 << 4 == 0 || *known >> (VISITED + row as u32) & 1 != 0 {
                        continue;
                    }
                    let refined = 1 << (REFINED + row as u32);
                    let context = match (*known & refined != 0, around & NEIGHBORS != 0) {
                        (true, _) => 2,
                        (false, true) => 1,
                        (false, false) => 0,
                    };
                    let is_one = decisions.refinement(&mut self.contexts, context);
                    // The half a unit from the last plane becomes a whole
                    // one of this, or nothing, and a new half.
                    let value = &mut self.values[(y + row) * self.width + x];
                    *value = value.wrapping_add(if is_one { half } else { half.wrapping_neg() });
                    *known |= refined;
                }
            }
        }
    }

    /// The third pass: all pixels the others left.
    fn clean_up(&mut self, coded: &mut MqDecoder<'_>, table: &[u8; 512], plane: u32) {
        let row_len = self.width + 2;
        for (stripe, y) in (0..self.height).step_by(STRIPE).enumerate() {
            let rows = (self.height - y).min(STRIPE);
            for x in 0..self.width {
                let at = (stripe + 1) * row_len + x + 1;
                let known = self.known[at];
                let mut first = 0;
                if known & (ALL_SIGNIFICANT | ALL_VISITED) == 0 && rows == STRIPE {
                    // Four pixels with nothing near are coded together, up
                    // to the first with a one bit.
                    if coded.decode(&mut self.contexts[RUN_CONTEXT]) == 0 {
                        continue;
                    }
                    let mut plain = || coded.decode(&mut self.contexts[PLAIN_CONTEXT]) as usize;
                    let row = plain() << 1 | plain();
                    self.start_pixel(coded, at, (y + row) * self.width + x, row, plane);
                    first = row + 1;
                }
                for row in first..rows {
                    let known = self.known[at];
                    let around = known >> (row * 3);
                    if around & 1 << 4 != 0 || known >> (VISITED + row as u32) & 1 != 0 {
                        continue;
                    }
                    let context = table[(around & NEIGHBORS) as usize];
                    if coded.significance(&mut self.contexts, context) {
                        self.start_pixel(coded, at, (y + row) * self.width + x, row, plane);
                    }
                }
                self.known[at] &= !ALL_VISITED;
            }
        }
    }

    /// Reads the sign of a pixel whose first one bit is in `plane`, and
    /// tells its neighbors. `at` is its stripe's column, and `index` its
    /// place among the values.
    #[inline]
    fn start_pixel(&mut self, decisions: &mut impl Decisions, at: usize, index: usize, row: usize, plane: u32) {
        let row_len = self.width + 2;
        let own = self.known[at];
        let sign = NEGATIVE + row as u32;
        let around = own >> (row * 3) & 0b1010_1010
            | own >> sign & 1
            | (self.known[at - 1] >> (sign + 1) & 1) << 2
            | (self.known[at + 1] >> (sign + 1) & 1) << 4
            | (own >> (sign + 2) & 1) << 6;
        let is_negative = decisions.sign(&mut self.contexts, SIGNS[around as usize]);
        self.values[index] = 3 << plane | if is_negative { SIGN } else { 0 };
        // Its bits as the pixels to its left, above and below, and to its
        // right have them, for the rows of three from its stripe on.
        let mut tell = |at: usize, row: usize| {
            self.known[at - 1] |= 0b100 << (row * 3);
            self.known[at] |= 0b010 << (row * 3) | u32::from(is_negative) << (NEGATIVE + row as u32);
            self.known[at + 1] |= 0b001 << (row * 3);
        };
        tell(at, row + 1);
        if row == 0 && !self.is_causal {
            tell(at - row_len, STRIPE + 1);
        }
        if row == STRIPE - 1 {
            tell(at + row_len, 0);
        }
    }
}

// ========================================================================
// Decisions
// ========================================================================

impl Decisions for MqDecoder<'_> {
    #[inline]
    fn significance(&mut self, contexts: &mut [Context; CONTEXTS], context: u8) -> bool {
        self.decode(&mut contexts[usize::from(context)]) == 1
    }

    #[inline]
    fn refinement(&mut self, contexts: &mut [Context; CONTEXTS], context: usize) -> bool {
        self.decode(&mut contexts[REFINE_CONTEXTS + context]) == 1
    }

    #[inline]
    fn sign(&mut self, contexts: &mut [Context; CONTEXTS], entry: u8) -> bool {
        let is_one = self.decode(&mut contexts[SIGN_CONTEXTS + usize::from(entry & 0x7F)]) == 1;
        is_one != (entry & 0x80 != 0)
    }
}

impl PlainBits<'_> {
    /// The next bit; ones, past the end.
    fn read(&mut self) -> bool {
        if self.left == 0 {
            // The highest bit after a byte of ones is no data.
            self.left = if self.last == 0xFF { 7 } else { 8 };
            self.last = match self.data {
                [next, rest @ ..] => {
                    self.data = rest;
                    *next
                }
                [] => 0xFF,
            };
        }
        self.left -= 1;
        self.last >> self.left & 1 == 1
    }
}

impl Decisions for PlainBits<'_> {
    fn significance(&mut self, _contexts: &mut [Context; CONTEXTS], _context: u8) -> bool {
        self.read()
    }

    fn refinement(&mut self, _contexts: &mut [Context; CONTEXTS], _context: usize) -> bool {
        self.read()
    }

    fn sign(&mut self, _contexts: &mut [Context; CONTEXTS], _entry: u8) -> bool {
        self.read()
    }
}

// ========================================================================
// Segments
// ========================================================================

/// How many passes, from the pass `pass` on, are coded as one at most.
pub(super) fn passes_together(style: BlockStyle, pass: u32) -> u32 {
    if style.ends_each_pass() {
        return 1;
    }
    match pass.checked_sub(CODED_PASSES) {
        _ if !style.has_plain_passes() => u32::MAX,
        None => CODED_PASSES - pass,
        // Two written plainly, then one coded.
        Some(after) if after % 3 == 2 => 1,
        Some(after) => 2 - after % 3,
    }
}
