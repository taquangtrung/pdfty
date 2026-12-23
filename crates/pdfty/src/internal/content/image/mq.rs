//! The MQ arithmetic decoder, which JBIG2 (ITU-T T.88, Annex E) and
//! JPEG 2000 (ITU-T T.800, Annex C) share.

// ========================================================================
// Constants
// ========================================================================

/// The probability estimates: the size of the less probable symbol's
/// interval, the estimates to go to after the more and the less probable
/// symbol, and whether the latter swaps the two.
const ESTIMATES: [(u16, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true),
    (0x3401, 2, 6, false),
    (0x1801, 3, 9, false),
    (0x0AC1, 4, 12, false),
    (0x0521, 5, 29, false),
    (0x0221, 38, 33, false),
    (0x5601, 7, 6, true),
    (0x5401, 8, 14, false),
    (0x4801, 9, 14, false),
    (0x3801, 10, 14, false),
    (0x3001, 11, 17, false),
    (0x2401, 12, 18, false),
    (0x1C01, 13, 20, false),
    (0x1601, 29, 21, false),
    (0x5601, 15, 14, true),
    (0x5401, 16, 14, false),
    (0x5101, 17, 15, false),
    (0x4801, 18, 16, false),
    (0x3801, 19, 17, false),
    (0x3401, 20, 18, false),
    (0x3001, 21, 19, false),
    (0x2801, 22, 19, false),
    (0x2401, 23, 20, false),
    (0x2201, 24, 21, false),
    (0x1C01, 25, 22, false),
    (0x1801, 26, 23, false),
    (0x1601, 27, 24, false),
    (0x1401, 28, 25, false),
    (0x1201, 29, 26, false),
    (0x1101, 30, 27, false),
    (0x0AC1, 31, 28, false),
    (0x09C1, 32, 29, false),
    (0x08A1, 33, 30, false),
    (0x0521, 34, 31, false),
    (0x0441, 35, 32, false),
    (0x02A1, 36, 33, false),
    (0x0221, 37, 34, false),
    (0x0141, 38, 35, false),
    (0x0111, 39, 36, false),
    (0x0085, 40, 37, false),
    (0x0049, 41, 38, false),
    (0x0025, 42, 39, false),
    (0x0015, 43, 40, false),
    (0x0009, 44, 41, false),
    (0x0005, 45, 42, false),
    (0x0001, 45, 43, false),
    (0x5601, 46, 46, false),
];

/// [`ESTIMATES`] by a context's whole state, so that a decision takes one
/// lookup. The unused states at the end are never reached.
#[expect(clippy::cast_possible_truncation, reason = "a bit")]
const STATES: [State; 128] = {
    let mut states = [State { interval: 0x5601, after_less: 0, after_more: 0 }; 128];
    let mut index = 0;
    while index < ESTIMATES.len() * 2 {
        let (interval, more, less, swaps) = ESTIMATES[index / 2];
        let symbol = (index % 2) as u8;
        states[index] = State {
            interval,
            after_less: less << 1 | if swaps { 1 - symbol } else { symbol },
            after_more: more << 1 | symbol,
        };
        index += 1;
    }
    states
};

/// The interval is doubled until it has this bit.
const INTERVAL_TOP: u32 = 0x8000;

/// A byte above this after an 0xFF is a marker, not data.
const MAX_STUFFED: u8 = 0x8F;

// ========================================================================
// Data Structures
// ========================================================================

/// What a context has learned: which estimate it is at, and, in the lowest
/// bit, the more probable symbol.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Context(u8);

#[derive(Clone, Copy)]
struct State {
    interval: u16,
    after_less: u8,
    after_more: u8,
}

/// Decodes the decisions coded in some bytes. After the bytes it reads one
/// bits without end, as the encoder may leave them out.
#[derive(Clone, Debug)]
pub(crate) struct MqDecoder<'a> {
    code: u32,
    data: &'a [u8],
    interval: u32,
    /// The byte read last.
    position: usize,
    /// How many shifts until the next byte is needed.
    shifts: u32,
}

// ========================================================================
// Context
// ========================================================================

impl Context {
    /// A context at the estimate `index`, with 0 as the more probable
    /// symbol.
    pub(crate) const fn at(index: u8) -> Self {
        Self(index << 1)
    }
}

// ========================================================================
// MqDecoder
// ========================================================================

impl<'a> MqDecoder<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let mut decoder = Self { code: 0, data, interval: INTERVAL_TOP, position: 0, shifts: 0 };
        decoder.code = u32::from(decoder.byte_at(0)) << 16;
        decoder.read_byte();
        decoder.code <<= 7;
        decoder.shifts -= 7;
        decoder
    }

    /// Whether every byte has been read.
    pub(crate) fn is_at_end(&self) -> bool {
        self.position >= self.data.len()
    }

    fn byte_at(&self, position: usize) -> u8 {
        self.data.get(position).copied().unwrap_or(0xFF)
    }

    /// Takes in the next byte, or, at a marker, one bits.
    fn read_byte(&mut self) {
        let next = self.byte_at(self.position + 1);
        if self.byte_at(self.position) != 0xFF {
            self.position += 1;
            self.code += u32::from(next) << 8;
            self.shifts = 8;
        } else if next > MAX_STUFFED {
            self.code += 0xFF00;
            self.shifts = 8;
        } else {
            self.position += 1;
            self.code += u32::from(next) << 9;
            self.shifts = 7;
        }
    }

    /// The next decision, 0 or 1, in `context`.
    #[inline]
    pub(crate) fn decode(&mut self, context: &mut Context) -> u32 {
        let state = STATES[usize::from(context.0 & 0x7F)];
        let less = u32::from(state.interval);
        let symbol = u32::from(context.0 & 1);
        self.interval -= less;
        let is_less = if self.code >> 16 < less {
            // The interval kept for the more probable symbol is the larger
            // one, whichever that is.
            let is_less = self.interval >= less;
            self.interval = less;
            is_less
        } else {
            self.code -= less << 16;
            if self.interval & INTERVAL_TOP != 0 {
                return symbol;
            }
            self.interval < less
        };
        context.0 = if is_less { state.after_less } else { state.after_more };
        self.renormalize();
        symbol ^ u32::from(is_less)
    }

    /// Takes the next `count` decisions in `context` at once if all are 0
    /// and leave the context as it is; or else takes none.
    #[inline]
    pub(crate) fn skip_zeros(&mut self, context: Context, count: u32) -> bool {
        let state = STATES[usize::from(context.0 & 0x7F)];
        let taken = u32::from(state.interval) * count;
        let is_skipped = context.0 & 1 == 0 && self.code >> 16 >= taken && self.interval >= INTERVAL_TOP + taken;
        if is_skipped {
            self.interval -= taken;
            self.code -= taken << 16;
        }
        is_skipped
    }

    fn renormalize(&mut self) {
        loop {
            if self.shifts == 0 {
                self.read_byte();
            }
            let wanted = self.interval.leading_zeros() - INTERVAL_TOP.leading_zeros();
            let shift = wanted.min(self.shifts);
            self.interval <<= shift;
            self.code <<= shift;
            self.shifts -= shift;
            if shift == wanted {
                return;
            }
        }
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_the_standards_own_sequence_decodes() {
        // ITU-T T.88, H.2: 256 decisions in one context.
        let coded = [
            0x84, 0xC7, 0x3B, 0xFC, 0xE1, 0xA1, 0x43, 0x04, 0x02, 0x20, 0x00, 0x00, 0x41, 0x0D, 0xBB, 0x86, 0xF4, 0x31,
            0x7F, 0xFF, 0x88, 0xFF, 0x37, 0x47, 0x1A, 0xDB, 0x6A, 0xDF, 0xFF, 0xAC,
        ];
        let plain = [
            0x00, 0x02, 0x00, 0x51, 0x00, 0x00, 0x00, 0xC0, 0x03, 0x52, 0x87, 0x2A, 0xAA, 0xAA, 0xAA, 0xAA, 0x82, 0xC0,
            0x20, 0x00, 0xFC, 0xD7, 0x9E, 0xF6, 0xBF, 0x7F, 0xED, 0x90, 0x4F, 0x46, 0xA3, 0xBF,
        ];
        let mut data = MqDecoder::new(&coded);
        let mut context = Context::default();
        let read = plain.map(|_| (0..8).fold(0, |byte, _| byte << 1 | data.decode(&mut context)));
        assert_eq!(read, plain);
    }
}
