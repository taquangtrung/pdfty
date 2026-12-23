//! Reads bits, most significant first, as every bilevel coding packs them.

// ========================================================================
// Data Structures
// ========================================================================

/// A place in a run of bits. Past the end, every bit reads as 0.
#[derive(Clone, Debug)]
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    /// The bits read so far.
    position: usize,
}

// ========================================================================
// BitReader
// ========================================================================

impl<'a> BitReader<'a> {
    /// The most bits one read can take.
    pub(crate) const MAX_BITS: u32 = 32;

    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    /// The next `count` bits, of at most [`Self::MAX_BITS`], as a number.
    pub(crate) fn peek(&self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        let rest = self.data.get(self.position / 8..).unwrap_or_default();
        let window = if let Some(word) = rest.first_chunk::<8>() {
            u64::from_be_bytes(*word)
        } else {
            let mut word = [0; 8];
            word[..rest.len()].copy_from_slice(rest);
            u64::from_be_bytes(word)
        };
        #[expect(clippy::cast_possible_truncation, reason = "at most 32 bits are left")]
        let bits = (window << (self.position % 8) >> (u64::BITS - count)) as u32;
        bits
    }

    pub(crate) fn skip(&mut self, count: u32) {
        self.position = self.position.saturating_add(count as usize);
    }

    pub(crate) fn skip_bytes(&mut self, count: usize) {
        self.position = self.position.saturating_add(count.saturating_mul(8));
    }

    pub(crate) fn read(&mut self, count: u32) -> u32 {
        let bits = self.peek(count);
        self.skip(count);
        bits
    }

    /// Moves to the start of the next byte, unless at one.
    pub(crate) fn align(&mut self) {
        self.position = self.position.next_multiple_of(8);
    }

    /// Whether the next bit is the first of a byte.
    pub(crate) fn is_on_byte(&self) -> bool {
        self.position.is_multiple_of(8)
    }

    /// Whether every bit has been read.
    pub(crate) fn is_at_end(&self) -> bool {
        self.position >= self.data.len() * 8
    }

    /// Whether more bits have been read than there are.
    pub(crate) fn is_past_end(&self) -> bool {
        self.position > self.data.len() * 8
    }

    /// The bytes read, a part of one as a whole one.
    pub(crate) fn bytes_read(&self) -> usize {
        self.position.div_ceil(8).min(self.data.len())
    }

    /// The data from the next whole byte on.
    pub(crate) fn rest(&self) -> &'a [u8] {
        &self.data[self.bytes_read()..]
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reads_cross_bytes_and_pad_with_zeros() {
        let data = [0b1010_0101, 0xFF, 0x00, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE];
        let mut bits = BitReader::new(&data);
        assert_eq!([bits.read(3), bits.read(7), bits.read(0)], [0b101, 0b001_0111, 0]);
        bits.align();
        assert_eq!(bits.read(32), 0x0012_3456);
        bits.skip(20);
        assert!(!bits.is_at_end());
        assert_eq!(bits.peek(24), 0x00CD_E000);
        bits.skip(12);
        assert!(bits.is_at_end() && !bits.is_past_end());
        bits.skip(1);
        assert!(bits.is_past_end());
        assert_eq!(bits.rest(), []);
    }
}
