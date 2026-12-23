//! The RunLength filter.

use crate::internal::core::error::Result;
use crate::internal::core::filter::check_output_size;
use crate::internal::core::limits::Limits;

// ========================================================================
// Constants
// ========================================================================

const END_OF_DATA: u8 = 128;
const REPEAT_BASE: usize = 257;

// ========================================================================
// Decoding
// ========================================================================

/// Decodes `RunLengthDecode` data: a length byte under 128 copies that many
/// plus one bytes, one over 128 repeats the next byte 257 minus it times, and
/// 128 ends the data.
pub(crate) fn decode(data: &[u8], limits: &Limits) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(&length) = data.get(pos) {
        pos += 1;
        match length {
            END_OF_DATA => break,
            0..END_OF_DATA => {
                let end = (pos + usize::from(length) + 1).min(data.len());
                out.extend_from_slice(&data[pos..end]);
                pos = end;
            }
            _ => {
                let Some(&byte) = data.get(pos) else { break };
                pos += 1;
                out.resize(out.len() + REPEAT_BASE - usize::from(length), byte);
            }
        }
        check_output_size(out.len(), limits)?;
    }
    Ok(out)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_literal_and_repeat_runs() {
        assert_eq!(decode(b"\x02abc\xFDz\x80ignored", &Limits::default()).unwrap(), b"abczzzz");
    }
}
