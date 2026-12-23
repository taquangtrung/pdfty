//! The LZW filter.

use crate::internal::core::error::Result;
use crate::internal::core::filter::check_output_size;
use crate::internal::core::limits::Limits;

// ========================================================================
// Constants
// ========================================================================

const CLEAR_TABLE: u16 = 256;
const END_OF_DATA: u16 = 257;
const FIRST_FREE_CODE: u16 = 258;
const MAX_CODE_WIDTH: u32 = 12;
const MIN_CODE_WIDTH: u32 = 9;

// ========================================================================
// Data Structures
// ========================================================================

/// Reads codes of a changing width from the most significant bit first.
struct BitReader<'a> {
    bit_count: u32,
    bits: u32,
    data: &'a [u8],
    pos: usize,
}

// ========================================================================
// Decoding
// ========================================================================

/// Decodes `LZWDecode` data. `early_change` is the filter's `/EarlyChange`,
/// on unless it is 0.
pub(crate) fn decode(data: &[u8], early_change: bool, limits: &Limits) -> Result<Vec<u8>> {
    let mut reader = BitReader { bit_count: 0, bits: 0, data, pos: 0 };
    let mut table: Vec<Vec<u8>> = (0..=255).map(|byte| vec![byte]).collect();
    table.extend([Vec::new(), Vec::new()]);
    let mut width = MIN_CODE_WIDTH;
    let mut previous: Option<u16> = None;
    let mut out = Vec::new();
    while let Some(code) = reader.read(width) {
        match code {
            CLEAR_TABLE => {
                table.truncate(usize::from(FIRST_FREE_CODE));
                width = MIN_CODE_WIDTH;
                previous = None;
                continue;
            }
            END_OF_DATA => break,
            _ => {}
        }
        let entry = match (table.get(usize::from(code)), previous) {
            (Some(entry), _) => entry.clone(),
            // The code being defined right now: previous plus its own first byte.
            (None, Some(previous)) if usize::from(code) == table.len() => {
                let mut entry = table[usize::from(previous)].clone();
                entry.push(entry[0]);
                entry
            }
            // A code that cannot be valid ends the data.
            (None, _) => break,
        };
        out.extend_from_slice(&entry);
        check_output_size(out.len(), limits)?;
        if let Some(previous) = previous
            && table.len() < 1 << MAX_CODE_WIDTH
        {
            let mut new_entry = table[usize::from(previous)].clone();
            new_entry.push(entry[0]);
            table.push(new_entry);
        }
        previous = Some(code);
        let threshold = table.len() + usize::from(early_change);
        // The width grows to fit the next code, between 9 and 12 bits.
        width = (usize::BITS - threshold.leading_zeros()).clamp(MIN_CODE_WIDTH, MAX_CODE_WIDTH);
    }
    Ok(out)
}

// ========================================================================
// BitReader
// ========================================================================

impl BitReader<'_> {
    fn read(&mut self, width: u32) -> Option<u16> {
        while self.bit_count < width {
            let byte = *self.data.get(self.pos)?;
            self.pos += 1;
            self.bits = self.bits << 8 | u32::from(byte);
            self.bit_count += 8;
        }
        self.bit_count -= width;
        let code = (self.bits >> self.bit_count) & ((1 << width) - 1);
        self.bits &= (1 << self.bit_count) - 1;
        u16::try_from(code).ok()
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spec_example_decodes() {
        // The example from section 7.4.4.2 of ISO 32000-1.
        let data = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        assert_eq!(decode(&data, true, &Limits::default()).unwrap(), b"-----A---B");
    }
}
