//! Integers coded arithmetically (ITU-T T.88, Annex A).

use super::super::mq::{Context, MqDecoder};

// ========================================================================
// Constants
// ========================================================================

/// The ranges of a number's size: how many bits write its distance from
/// the range's start, and the start. Each but the last is told from the
/// larger ones by a 0.
const RANGES: [(u32, i64); 6] = [(2, 0), (4, 4), (6, 20), (8, 84), (12, 340), (32, 4436)];

/// How many contexts a kind of integer has.
const CONTEXTS: usize = 512;

// ========================================================================
// Data Structures
// ========================================================================

/// The contexts of one kind of integer.
#[derive(Clone, Debug)]
pub(super) struct IntegerContexts(Box<[Context; CONTEXTS]>);

/// The contexts of symbol numbers, all of one length in bits.
#[derive(Clone, Debug)]
pub(super) struct SymbolContexts {
    bits: u32,
    contexts: Vec<Context>,
}

// ========================================================================
// Decoding
// ========================================================================

impl Default for IntegerContexts {
    fn default() -> Self {
        Self(Box::new([Context::default(); CONTEXTS]))
    }
}

impl IntegerContexts {
    /// The next integer, or `None` for the out-of-band value.
    pub(super) fn decode(&mut self, coded: &mut MqDecoder<'_>) -> Option<i64> {
        // The bits so far, after a 1; once there are nine, the last eight
        // after a 1.
        let mut before = 1;
        let mut bit = || {
            let bit = coded.decode(&mut self.0[before]);
            before = (before << 1 | bit as usize) & (CONTEXTS - 1) | before & (CONTEXTS / 2);
            bit
        };
        let negative = bit() == 1;
        let last = RANGES.len() - 1;
        let range = (0..last).find(|_| bit() == 0).unwrap_or(last);
        let (bits, start) = RANGES[range];
        let size = start + (0..bits).fold(0, |value, _| value << 1 | i64::from(bit()));
        match (negative, size) {
            (true, 0) => None,
            (true, _) => Some(-size),
            (false, _) => Some(size),
        }
    }
}

impl SymbolContexts {
    pub(super) fn new(bits: u32) -> Self {
        Self { bits, contexts: vec![Context::default(); 1 << bits] }
    }

    /// The next symbol's number.
    pub(super) fn decode(&mut self, coded: &mut MqDecoder<'_>) -> usize {
        let start = 1_usize << self.bits;
        let before =
            (0..self.bits).fold(1, |before, _| before << 1 | coded.decode(&mut self.contexts[before]) as usize);
        before - start
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_long_integers_stay_in_their_contexts() {
        // One bits without end: the longest and most negative number there
        // is, whose 38 bits go through the upper half of the contexts.
        let mut contexts = IntegerContexts::default();
        let decoded = contexts.decode(&mut MqDecoder::new(&[]));
        assert!(decoded.is_none_or(|value| value.abs() < 1 << 33));
    }
}
