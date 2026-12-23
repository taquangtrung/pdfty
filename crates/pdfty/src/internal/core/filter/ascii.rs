//! The ASCIIHex and ASCII85 filters.

use crate::internal::core::error::Result;
use crate::internal::core::filter::check_output_size;
use crate::internal::core::limits::Limits;
use crate::internal::core::syntax::lexer::hex_value;

// ========================================================================
// Constants
// ========================================================================

const ASCII85_BASE: u32 = 85;
const ASCII85_FIRST: u8 = b'!';
const ASCII85_GROUP: usize = 5;
const ASCII85_LAST: u8 = b'u';
const ASCII85_PAD: u8 = b'u';

// ========================================================================
// Decoding
// ========================================================================

/// Decodes `ASCIIHexDecode` data: hex digit pairs up to `>`, whitespace and
/// other bytes skipped, an odd last digit padded with zero.
pub(crate) fn decode_ascii_hex(data: &[u8], limits: &Limits) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut high: Option<u8> = None;
    for &byte in data {
        if byte == b'>' {
            break;
        }
        let Some(value) = hex_value(byte) else { continue };
        match high.take() {
            Some(high) => out.push(high << 4 | value),
            None => high = Some(value),
        }
    }
    if let Some(high) = high {
        out.push(high << 4);
    }
    check_output_size(out.len(), limits)?;
    Ok(out)
}

/// Decodes `ASCII85Decode` data up to `~>`.
pub(crate) fn decode_ascii85(data: &[u8], limits: &Limits) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() * 4 / ASCII85_GROUP);
    let mut group = [0_u8; ASCII85_GROUP];
    let mut filled = 0;
    for &byte in data {
        match byte {
            b'~' => break,
            b'z' if filled == 0 => out.extend_from_slice(&[0; 4]),
            ASCII85_FIRST..=ASCII85_LAST => {
                group[filled] = byte - ASCII85_FIRST;
                filled += 1;
                if filled == ASCII85_GROUP {
                    out.extend_from_slice(&group_value(group).to_be_bytes());
                    filled = 0;
                }
            }
            // Whitespace and stray bytes are skipped.
            _ => {}
        }
        check_output_size(out.len(), limits)?;
    }
    if filled > 1 {
        // A partial group of n characters is padded with 'u' and gives n - 1 bytes.
        group[filled..].fill(ASCII85_PAD - ASCII85_FIRST);
        out.extend_from_slice(&group_value(group).to_be_bytes()[..filled - 1]);
    }
    Ok(out)
}

fn group_value(group: [u8; ASCII85_GROUP]) -> u32 {
    // Groups over 2^32 - 1 are invalid; wrapping keeps decoding going.
    group.iter().fold(0_u32, |value, &digit| value.wrapping_mul(ASCII85_BASE).wrapping_add(u32::from(digit)))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ascii85_decodes_groups_z_and_partial_tail() {
        let limits = Limits::default();
        assert_eq!(decode_ascii85(b"87cURD]i,\"Ebo80~>", &limits).unwrap(), b"Hello World!");
        assert_eq!(decode_ascii85(b"z87cUR~>", &limits).unwrap(), b"\0\0\0\0Hell");
    }

    #[test]
    fn test_ascii_hex_pads_odd_digit() {
        assert_eq!(decode_ascii_hex(b"48 6 >", &Limits::default()).unwrap(), b"H\x60");
    }
}
