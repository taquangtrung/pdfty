//! The Flate filter.

use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::inflate_flags::{
    TINFL_FLAG_IGNORE_ADLER32, TINFL_FLAG_PARSE_ZLIB_HEADER, TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
};
use miniz_oxide::inflate::core::{DecompressorOxide, decompress};

use crate::internal::core::error::{Error, Result};
use crate::internal::core::filter::check_output_size;
use crate::internal::core::limits::Limits;

// ========================================================================
// Constants
// ========================================================================

/// The first output buffer, as a multiple of the input's size; it doubles
/// as it fills.
const FIRST_GROWTH: usize = 4;
const MIN_OUTPUT: usize = 64 * 1024;
const ZLIB_DEFLATE_METHOD: u8 = 8;
const ZLIB_HEADER_CHECK: u16 = 31;

// ========================================================================
// Decoding
// ========================================================================

/// Inflates zlib data. Data without a valid zlib header is read as raw
/// deflate, and a stream that is cut off or corrupt keeps what was decoded
/// before the damage, as other readers do.
pub(crate) fn decode(data: &[u8], limits: &Limits) -> Result<Vec<u8>> {
    let zlib = has_zlib_header(data);
    let out = inflate_lenient(data, zlib, limits)?;
    if out.is_empty() && !data.is_empty() {
        return Err(Error::corrupt("FlateDecode", "invalid deflate data"));
    }
    Ok(out)
}

fn has_zlib_header(data: &[u8]) -> bool {
    match data {
        [method, flags, ..] => {
            method & 0x0F == ZLIB_DEFLATE_METHOD && u16::from_be_bytes([*method, *flags]) % ZLIB_HEADER_CHECK == 0
        }
        _ => false,
    }
}

/// Inflates until the stream ends, the input runs out, or the data is
/// corrupt, keeping everything decoded until then. Output goes straight
/// into one buffer, which the decoder reads back for its matches; the
/// checksum is not checked, as a bad one loses no data.
fn inflate_lenient(mut input: &[u8], zlib: bool, limits: &Limits) -> Result<Vec<u8>> {
    let header = if zlib { TINFL_FLAG_PARSE_ZLIB_HEADER } else { 0 };
    let flags = header | TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF | TINFL_FLAG_IGNORE_ADLER32;
    let mut decompressor = Box::<DecompressorOxide>::default();
    // One byte past the limit is enough to tell the limit was passed.
    let cap = usize::try_from(limits.max_decoded_size).unwrap_or(usize::MAX).saturating_add(1);
    let mut out = vec![0; input.len().saturating_mul(FIRST_GROWTH).clamp(MIN_OUTPUT.min(cap), cap)];
    let mut written = 0;
    loop {
        limits.check_cancelled()?;
        let (status, consumed, produced) = decompress(&mut decompressor, input, &mut out, written, flags);
        written += produced;
        check_output_size(written, limits)?;
        input = input.get(consumed..).unwrap_or_default();
        match status {
            TINFLStatus::HasMoreOutput => {
                let grown = out.len().saturating_mul(2).min(cap);
                out.resize(grown, 0);
            }
            TINFLStatus::Adler32Mismatch
            | TINFLStatus::BadParam
            | TINFLStatus::Done
            | TINFLStatus::Failed
            | TINFLStatus::FailedCannotMakeProgress
            | TINFLStatus::NeedsMoreInput => {
                out.truncate(written);
                return Ok(out);
            }
        }
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use miniz_oxide::deflate::{compress_to_vec, compress_to_vec_zlib};

    use super::*;

    #[test]
    fn test_raw_deflate_without_header_is_accepted() {
        let packed = compress_to_vec(b"raw deflate data", 6);
        assert_eq!(decode(&packed, &Limits::default()).unwrap(), b"raw deflate data");
    }

    #[test]
    fn test_truncated_stream_keeps_decoded_prefix() {
        let text = vec![b'a'; 100_000];
        let packed = compress_to_vec_zlib(&text, 0);
        let out = decode(&packed[..packed.len() / 2], &Limits::default()).unwrap();
        assert!(!out.is_empty() && text.starts_with(&out));
    }

    #[test]
    fn test_decompression_bomb_hits_limit() {
        let packed = compress_to_vec_zlib(&vec![0; 1_000_000], 9);
        let limits = Limits { max_decoded_size: 1000, ..Limits::default() };
        assert!(matches!(decode(&packed, &limits), Err(Error::Limit(_))));
    }
}
