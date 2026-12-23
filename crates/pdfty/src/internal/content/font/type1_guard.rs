//! A guard against Type 1 fonts that `read-fonts` would take exponential
//! time to parse.
//!
//! Its PostScript parser, after each integer, peeks at the next token by
//! parsing it, so a procedure opened straight after an integer is parsed
//! twice, and one nested in it four times: the cost doubles with each such
//! procedure on a chain of nested ones. Real fonts nest one or two, as in
//! `0 1 255 {...} for`; a hostile font nests dozens. This module counts the
//! longest such chain, in the clear text and in the decrypted private
//! dictionary, reading tokens as that parser does, so that a font over the
//! cap is refused before the parser sees it.

// ========================================================================
// Constants
// ========================================================================

/// The most procedures opened after an integer on one nesting chain that a
/// font may have: parsing costs up to 2 to this power times its length.
const MAX_PEEKED_PROCEDURES: usize = 12;

/// The tag of a PFB segment of clear text, and of binary data.
const PFB_TEXT: [u8; 2] = [0x80, 0x01];
const PFB_BINARY: [u8; 2] = [0x80, 0x02];
/// A PFB segment header: the tag and a little-endian length.
const PFB_HEADER_LEN: usize = 6;

/// The eexec cipher: its seed and constants, and the random bytes it
/// starts with.
const EEXEC_SEED: u16 = 55665;
const CIPHER_C1: u16 = 52845;
const CIPHER_C2: u16 = 22719;
const EEXEC_PREFIX_LEN: usize = 4;

/// The token that starts the private dictionary.
const EEXEC: &[u8] = b"eexec";
/// The tokens a binary blob's length comes before.
const BINARY_MARKERS: [&[u8]; 2] = [b"RD", b"-|"];

// ========================================================================
// Data Structures
// ========================================================================

/// What a scan of PostScript found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Scan {
    /// Where the private dictionary's data starts, after `eexec`.
    eexec_end: Option<usize>,
    /// The longest chain of nested procedures each opened after an integer.
    peeked: usize,
}

// ========================================================================
// Guard
// ========================================================================

/// Whether `data`, a Type 1 font as PFA or PFB, can be parsed in time.
pub(crate) fn is_parsable_in_time(data: &[u8]) -> bool {
    if data.starts_with(&PFB_TEXT) {
        let Some(text_len) = segment_len(data, 0) else { return true };
        let Some(text) = data.get(PFB_HEADER_LEN..PFB_HEADER_LEN.saturating_add(text_len)) else { return true };
        let binary = pfb_binary_segments(&data[PFB_HEADER_LEN + text.len()..]);
        return scan(text, false).peeked <= MAX_PEEKED_PROCEDURES
            && scan(&decrypt(binary), false).peeked <= MAX_PEEKED_PROCEDURES;
    }
    let clear = scan(data, true);
    if clear.peeked > MAX_PEEKED_PROCEDURES {
        return false;
    }
    let Some(start) = clear.eexec_end.map(|end| private_start(data, end)) else { return true };
    let private = &data[start..];
    let encrypted =
        if private.len() >= EEXEC_PREFIX_LEN && private[..EEXEC_PREFIX_LEN].iter().all(u8::is_ascii_hexdigit) {
            decode_hex(private)
        } else {
            private.to_vec()
        };
    scan(&decrypt(encrypted), false).peeked <= MAX_PEEKED_PROCEDURES
}

/// Counts, over `data`, the open procedures opened after a letter or a
/// digit, the end of any token the parser may read as an integer. Inside a
/// procedure the parser reads tokens one byte off, so nothing there is
/// skipped as a comment or a string; at the top level the binary blobs it
/// skips are skipped, and with `until_eexec` the scan stops after `eexec`.
fn scan(data: &[u8], until_eexec: bool) -> Scan {
    let mut found = Scan::default();
    // For each open procedure, whether it counts.
    let mut open: Vec<bool> = Vec::new();
    let mut peeked = 0;
    let mut previous = b' ';
    let mut at = 0;
    while let Some(&byte) = data.get(at) {
        at += 1;
        match byte {
            b'{' => {
                let counts = previous.is_ascii_alphanumeric();
                open.push(counts);
                peeked += usize::from(counts);
                found.peeked = found.peeked.max(peeked);
            }
            b'}' => peeked -= open.pop().map_or(0, usize::from),
            b'%' if open.is_empty() => at = skip_while(data, at, |byte| byte != b'\n' && byte != b'\r'),
            b'(' if open.is_empty() => at = skip_literal_string(data, at),
            // A name, and a hex string but not `<<`, as the parser reads
            // them, so neither can pass for `eexec`.
            b'/' if open.is_empty() => at = skip_while(data, at, |byte| !is_special_or_whitespace(byte)),
            b'<' if open.is_empty() && data.get(at) != Some(&b'<') => {
                at = skip_while(data, at, |byte| byte != b'>').saturating_add(1);
            }
            _ if open.is_empty() && !is_special_or_whitespace(byte) => {
                let start = at - 1;
                at = skip_while(data, at, |byte| !is_special_or_whitespace(byte));
                let token = &data[start..at];
                if until_eexec && token == EEXEC {
                    found.eexec_end = Some(at);
                    return found;
                }
                if is_integer(token)
                    && let Some(skipped) = binary_blob_end(data, at, token)
                {
                    at = skipped;
                    previous = b' ';
                    continue;
                }
                previous = token[token.len() - 1];
                continue;
            }
            _ => {}
        }
        if !is_whitespace(byte) {
            previous = byte;
        }
    }
    found
}

/// After the integer `length` that ends at `at`: if `RD` or `-|` follows,
/// the end of the binary blob the parser skips.
fn binary_blob_end(data: &[u8], at: usize, length: &[u8]) -> Option<usize> {
    let marker_start = skip_while(data, at, is_whitespace);
    let marker_end = skip_while(data, marker_start, |byte| !is_special_or_whitespace(byte));
    if !BINARY_MARKERS.contains(&&data[marker_start..marker_end]) {
        return None;
    }
    let length: usize = std::str::from_utf8(length).ok()?.parse().ok()?;
    // The marker, one space, then the blob.
    Some(marker_end.saturating_add(1).saturating_add(length).min(data.len()))
}

/// Where the private dictionary starts after `eexec`, skipping white space
/// as FreeType does: a carriage return ends it unless a line feed follows.
fn private_start(data: &[u8], mut at: usize) -> usize {
    let mut line_feed: Option<usize> = None;
    while let Some(&byte) = data.get(at) {
        match byte {
            b' ' | b'\t' => {}
            b'\n' => line_feed = Some(at),
            b'\r' => {
                let next = *line_feed.get_or_insert_with(|| {
                    data[at..].iter().position(|&byte| byte == b'\n').map_or(0, |offset| offset + at)
                });
                if next < at {
                    break;
                }
            }
            _ => break,
        }
        at += 1;
    }
    at
}

/// The PFB binary segments that follow the clear text, joined.
fn pfb_binary_segments(mut data: &[u8]) -> Vec<u8> {
    let mut joined = Vec::new();
    while data.starts_with(&PFB_BINARY) {
        let Some(len) = segment_len(data, 0) else { break };
        let Some(segment) = data.get(PFB_HEADER_LEN..PFB_HEADER_LEN.saturating_add(len)) else { break };
        joined.extend_from_slice(segment);
        data = &data[PFB_HEADER_LEN + len..];
    }
    joined
}

/// The length a PFB segment header at `at` gives.
fn segment_len(data: &[u8], at: usize) -> Option<usize> {
    let bytes: [u8; 4] = data.get(at + 2..at + PFB_HEADER_LEN)?.try_into().ok()?;
    usize::try_from(u32::from_le_bytes(bytes)).ok()
}

/// eexec decryption, without the random bytes it starts with.
fn decrypt(encrypted: impl AsRef<[u8]>) -> Vec<u8> {
    let mut seed = EEXEC_SEED;
    let mut plain: Vec<u8> = encrypted
        .as_ref()
        .iter()
        .map(|&byte| {
            let [high, _] = seed.to_be_bytes();
            seed = u16::from(byte).wrapping_add(seed).wrapping_mul(CIPHER_C1).wrapping_add(CIPHER_C2);
            byte ^ high
        })
        .collect();
    plain.drain(..EEXEC_PREFIX_LEN.min(plain.len()));
    plain
}

/// Hex digits to bytes, skipping white space and stopping at anything else.
fn decode_hex(data: &[u8]) -> Vec<u8> {
    let digits: Vec<u8> = data
        .iter()
        .copied()
        .filter(|&byte| !is_whitespace(byte))
        .map_while(|byte| char::from(byte).to_digit(16).and_then(|digit| u8::try_from(digit).ok()))
        .collect();
    digits.chunks(2).map(|pair| (pair[0] << 4) | pair.get(1).copied().unwrap_or(0)).collect()
}

/// The end of the literal string that starts before `at`.
fn skip_literal_string(data: &[u8], mut at: usize) -> usize {
    let mut depth = 1_usize;
    while let Some(&byte) = data.get(at) {
        at += 1;
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            b'\\' => at += 1,
            _ => {}
        }
    }
    at
}

fn skip_while(data: &[u8], mut at: usize, keep: impl Fn(u8) -> bool) -> usize {
    while data.get(at).is_some_and(|&byte| keep(byte)) {
        at += 1;
    }
    at
}

/// Whether the parser may read `token` as an integer: it starts with a
/// digit or a minus sign and has no decimal point.
fn is_integer(token: &[u8]) -> bool {
    token.first().is_some_and(|&first| first.is_ascii_digit() || first == b'-') && !token.contains(&b'.')
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\r' | b'\t' | b'\0' | 0x0C)
}

fn is_special_or_whitespace(byte: u8) -> bool {
    is_whitespace(byte) || matches!(byte, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// eexec encryption, after four zero bytes, the inverse of [`decrypt`].
    fn encrypt(plain: &[u8]) -> Vec<u8> {
        let mut seed = EEXEC_SEED;
        [0_u8; EEXEC_PREFIX_LEN]
            .iter()
            .chain(plain)
            .map(|&byte| {
                let [high, _] = seed.to_be_bytes();
                let cipher = byte ^ high;
                seed = u16::from(cipher).wrapping_add(seed).wrapping_mul(CIPHER_C1).wrapping_add(CIPHER_C2);
                cipher
            })
            .collect()
    }

    fn nested(depth: usize) -> Vec<u8> {
        let mut text = Vec::new();
        for _ in 0..depth {
            text.extend_from_slice(b"0 { ");
        }
        text
    }

    #[test]
    fn test_counts_open_procedures_opened_after_a_token() {
        assert_eq!(scan(b"/Encoding 256 array 0 1 255 {1 index exch /.notdef put} for", false).peeked, 1);
        assert_eq!(scan(b"[{ { { { } } } }]", false).peeked, 0);
        assert_eq!(scan(&nested(5), false).peeked, 5);
        // Closed procedures leave the chain.
        assert_eq!(scan(b"0 { } 0 { } 0 { }", false).peeked, 1);
        // Inside a procedure the parser reads `y0` as `0`.
        assert_eq!(scan(b"{y0{y0{", false).peeked, 2);
    }

    #[test]
    fn test_top_level_comments_strings_and_binary_blobs_hold_no_procedures() {
        assert_eq!(scan(b"% 0 { 0 {\n(0 { 0 {) <0A0B>", false).peeked, 0);
        // Only the token `eexec` ends the clear text.
        assert_eq!(scan(b"/eexec <eexec> (eexec) % eexec\n eexec", true).eexec_end, Some(37));
        assert_eq!(scan(b"/a 8 RD 0{0{0{0{ ND 0 {", false).peeked, 1);
        // Inside a procedure, a comment hides nothing.
        assert_eq!(scan(b"{ % 0{0{", false).peeked, 2);
    }

    #[test]
    fn test_refuses_deep_nesting_in_clear_text_and_private_dictionary() {
        let header = b"%!PS-AdobeFont-1.0: Test\n".to_vec();
        let mut clear = header.clone();
        clear.extend(nested(MAX_PEEKED_PROCEDURES + 1));
        assert!(!is_parsable_in_time(&clear));

        let mut shallow = header.clone();
        shallow.extend(nested(MAX_PEEKED_PROCEDURES));
        assert!(is_parsable_in_time(&shallow));

        // The same nesting, hidden in the encrypted private dictionary.
        let mut private = header;
        private.extend_from_slice(b"currentfile eexec\n");
        private.extend(encrypt(&nested(MAX_PEEKED_PROCEDURES + 1)));
        assert!(!is_parsable_in_time(&private));
    }
}
