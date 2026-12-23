//! Splits PDF bytes into tokens.
//!
//! The lexer works on a window of the file. When a token could continue past
//! the end of the window it fails with [`Error::UnexpectedEof`], so the
//! caller can read a larger window and try again. Only a window that ends at
//! the end of its data (`complete`) ends tokens at its last byte.

use bytes::Bytes;

use crate::internal::core::error::{Error, Result};
use crate::internal::core::syntax::object::{Name, PdfString, StringFormat};

// ========================================================================
// Constants
// ========================================================================

const OCTAL_ESCAPE_DIGITS: usize = 3;

// ========================================================================
// Data Structures
// ========================================================================

/// Reads tokens from a window of bytes.
#[derive(Clone, Debug)]
pub(crate) struct Lexer<'a> {
    base: u64,
    complete: bool,
    data: &'a [u8],
    pos: usize,
}

/// One token.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Token<'a> {
    ArrayEnd,
    ArrayStart,
    DictEnd,
    DictStart,
    Integer(i64),
    Keyword(&'a [u8]),
    Name(Name),
    Real(f64),
    String(PdfString),
}

// ========================================================================
// Lexer
// ========================================================================

impl<'a> Lexer<'a> {
    /// A lexer over `data`, which starts at file offset `base`.
    ///
    /// `complete` says the data ends where the file (or decoded stream) does.
    pub(crate) fn new(data: &'a [u8], base: u64, complete: bool) -> Self {
        Self { base, complete, data, pos: 0 }
    }

    // --------------------------------------------------------------------
    // Position
    // --------------------------------------------------------------------

    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub(crate) fn set_position(&mut self, pos: usize) {
        self.pos = pos.min(self.data.len());
    }

    /// The file offset of the current position.
    pub(crate) fn offset(&self) -> u64 {
        self.base + self.pos as u64
    }

    /// Whether the window ends where the data does.
    pub(crate) fn is_complete(&self) -> bool {
        self.complete
    }

    pub(crate) fn remaining(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    pub(crate) fn eof_error(&self) -> Error {
        Error::UnexpectedEof(self.base + self.data.len() as u64)
    }

    // --------------------------------------------------------------------
    // Tokens
    // --------------------------------------------------------------------

    /// Skips whitespace and comments.
    pub(crate) fn skip_whitespace(&mut self) {
        while let Some(&byte) = self.data.get(self.pos) {
            if is_whitespace(byte) {
                self.pos += 1;
            } else if byte == b'%' {
                while self.data.get(self.pos).is_some_and(|&b| !is_eol(b)) {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    /// Reads the next token.
    pub(crate) fn next_token(&mut self) -> Result<Token<'a>> {
        self.skip_whitespace();
        let Some(&byte) = self.data.get(self.pos) else {
            return Err(self.eof_error());
        };
        match byte {
            b'[' => {
                self.pos += 1;
                Ok(Token::ArrayStart)
            }
            b']' => {
                self.pos += 1;
                Ok(Token::ArrayEnd)
            }
            b'<' => self.read_angle_open(),
            b'>' => self.read_dict_end(),
            b'(' => self.read_literal_string(),
            b'/' => self.read_name(),
            b'{' | b'}' => {
                self.pos += 1;
                Ok(Token::Keyword(&self.data[self.pos - 1..self.pos]))
            }
            b'+' | b'-' | b'.' | b'0'..=b'9' => self.read_number(),
            _ if is_delimiter(byte) => Err(Error::syntax(self.offset(), "a token")),
            _ => self.read_keyword(),
        }
    }

    fn read_angle_open(&mut self) -> Result<Token<'a>> {
        match self.data.get(self.pos + 1) {
            Some(b'<') => {
                self.pos += 2;
                Ok(Token::DictStart)
            }
            Some(_) => self.read_hex_string(),
            None if self.complete => Err(Error::syntax(self.offset(), "a token")),
            None => Err(self.eof_error()),
        }
    }

    fn read_dict_end(&mut self) -> Result<Token<'a>> {
        match self.data.get(self.pos + 1) {
            Some(b'>') => {
                self.pos += 2;
                Ok(Token::DictEnd)
            }
            Some(_) => Err(Error::syntax(self.offset(), "'>>'")),
            None if self.complete => Err(Error::syntax(self.offset(), "'>>'")),
            None => Err(self.eof_error()),
        }
    }

    /// Reads a run of regular characters, failing if it may continue past
    /// the window.
    fn read_regular_run(&mut self) -> Result<&'a [u8]> {
        let start = self.pos;
        while self.data.get(self.pos).is_some_and(|&b| is_regular(b)) {
            self.pos += 1;
        }
        if self.pos == self.data.len() && !self.complete {
            self.pos = start;
            return Err(self.eof_error());
        }
        Ok(&self.data[start..self.pos])
    }

    fn read_keyword(&mut self) -> Result<Token<'a>> {
        Ok(Token::Keyword(self.read_regular_run()?))
    }

    fn read_number(&mut self) -> Result<Token<'a>> {
        let start = self.pos;
        let run = self.read_regular_run()?;
        let (negative, digits) = match run.split_first() {
            Some((b'-', rest)) => (true, rest),
            Some((b'+', rest)) => (false, rest),
            Some(_) | None => (false, run),
        };
        // Some writers emit "--5" or "-+5"; skip repeated signs.
        let digits = trim_leading_signs(digits);
        let numeric_len = digits.iter().take_while(|b| b.is_ascii_digit() || **b == b'.').count();
        // A minus inside a number, as in "0.00-50", ends it, and the digits
        // after it are dropped with it, as MuPDF reads them.
        let digits = match digits.split_at(numeric_len) {
            (number, [b'-', tail @ ..])
                if numeric_len > 0 && tail.iter().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-')) =>
            {
                number
            }
            _ => digits,
        };
        if numeric_len < digits.len() {
            // A run such as "1abc" is a keyword, not a number.
            self.pos = start;
            return self.read_keyword();
        }
        if digits.contains(&b'.') {
            return Ok(Token::Real(parse_real(digits, negative)));
        }
        Ok(parse_integer(digits, negative))
    }

    fn read_name(&mut self) -> Result<Token<'a>> {
        self.pos += 1;
        let run = self.read_regular_run()?;
        let mut name = Vec::with_capacity(run.len());
        let mut index = 0;
        while index < run.len() {
            let decoded = (run[index] == b'#')
                .then(|| run.get(index + 1..index + 3))
                .flatten()
                .and_then(|pair| Some(hex_value(pair[0])? << 4 | hex_value(pair[1])?));
            if let Some(byte) = decoded {
                name.push(byte);
                index += 3;
            } else {
                name.push(run[index]);
                index += 1;
            }
        }
        Ok(Token::Name(Name::from(name)))
    }

    fn read_hex_string(&mut self) -> Result<Token<'a>> {
        self.pos += 1;
        let mut bytes = Vec::new();
        let mut high: Option<u8> = None;
        loop {
            let Some(&byte) = self.data.get(self.pos) else {
                return Err(self.eof_error());
            };
            self.pos += 1;
            if byte == b'>' {
                break;
            }
            // Characters other than hex digits are skipped, as other readers do.
            let Some(value) = hex_value(byte) else { continue };
            match high.take() {
                Some(high) => bytes.push(high << 4 | value),
                None => high = Some(value),
            }
        }
        if let Some(high) = high {
            bytes.push(high << 4);
        }
        Ok(Token::String(PdfString { bytes: Bytes::from(bytes), format: StringFormat::Hexadecimal }))
    }

    fn read_literal_string(&mut self) -> Result<Token<'a>> {
        self.pos += 1;
        let mut bytes = Vec::new();
        let mut depth = 0_u32;
        loop {
            let Some(&byte) = self.data.get(self.pos) else {
                return Err(self.eof_error());
            };
            self.pos += 1;
            match byte {
                b'(' => {
                    depth += 1;
                    bytes.push(byte);
                }
                b')' if depth == 0 => break,
                b')' => {
                    depth -= 1;
                    bytes.push(byte);
                }
                b'\\' => self.read_escape(&mut bytes)?,
                b'\r' => {
                    // An end of line in a string reads as a single line feed.
                    if self.data.get(self.pos) == Some(&b'\n') {
                        self.pos += 1;
                    }
                    bytes.push(b'\n');
                }
                _ => bytes.push(byte),
            }
        }
        Ok(Token::String(PdfString::literal(bytes)))
    }

    fn read_escape(&mut self, bytes: &mut Vec<u8>) -> Result<()> {
        let Some(&byte) = self.data.get(self.pos) else {
            return Err(self.eof_error());
        };
        self.pos += 1;
        match byte {
            b'n' => bytes.push(b'\n'),
            b'r' => bytes.push(b'\r'),
            b't' => bytes.push(b'\t'),
            b'b' => bytes.push(0x08),
            b'f' => bytes.push(0x0C),
            b'0'..=b'7' => {
                let mut value = u32::from(byte - b'0');
                for _ in 1..OCTAL_ESCAPE_DIGITS {
                    match self.data.get(self.pos) {
                        Some(&digit @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(digit - b'0');
                            self.pos += 1;
                        }
                        Some(_) | None => break,
                    }
                }
                // Values over 255 wrap, as the high bit is ignored by the spec.
                bytes.push((value & 0xFF) as u8);
            }
            b'\r' => {
                if self.data.get(self.pos) == Some(&b'\n') {
                    self.pos += 1;
                }
            }
            b'\n' => {}
            // An unknown escape stands for the character itself.
            other => bytes.push(other),
        }
        Ok(())
    }
}

// ========================================================================
// Character classes
// ========================================================================

pub(crate) fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b'\0' | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

pub(crate) fn is_eol(byte: u8) -> bool {
    matches!(byte, b'\n' | b'\r')
}

fn is_delimiter(byte: u8) -> bool {
    matches!(byte, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

pub(crate) fn is_regular(byte: u8) -> bool {
    !is_whitespace(byte) && !is_delimiter(byte)
}

pub(crate) fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn trim_leading_signs(mut digits: &[u8]) -> &[u8] {
    while let Some((b'-' | b'+', rest)) = digits.split_first() {
        digits = rest;
    }
    digits
}

fn parse_integer(digits: &[u8], negative: bool) -> Token<'static> {
    let mut value: i64 = 0;
    for &digit in digits {
        let Some(next) = value.checked_mul(10).and_then(|v| v.checked_add(i64::from(digit - b'0'))) else {
            // Too large for an integer: keep it as a real.
            return Token::Real(parse_real(digits, negative));
        };
        value = next;
    }
    Token::Integer(if negative { -value } else { value })
}

fn parse_real(digits: &[u8], negative: bool) -> f64 {
    // A second point ends the number, as in "1.2.3".
    let second_point = digits.iter().enumerate().filter(|(_, b)| **b == b'.').nth(1).map(|(index, _)| index);
    let digits = &digits[..second_point.unwrap_or(digits.len())];
    // The lexer only passes ASCII digits and one point here.
    let value = std::str::from_utf8(digits).ok().and_then(|text| text.parse::<f64>().ok()).unwrap_or(0.0);
    // A real past f64's range, such as 1e999, reads as the largest finite
    // one of its sign, which a save writes back as itself; no text writes
    // an infinity, and a drawing sees both as one.
    let value = if value.is_infinite() { f64::MAX.copysign(value) } else { value };
    if negative { -value } else { value }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn test_real_past_the_range_reads_as_the_largest_finite_one() {
        assert_eq!(parse_real(b"1e999", false).to_bits(), f64::MAX.to_bits());
        assert_eq!(parse_real(b"1e999", true).to_bits(), f64::MIN.to_bits());
        assert_eq!(parse_real(b"2.5", false).to_bits(), 2.5_f64.to_bits());
    }

    fn tokens(data: &[u8]) -> Vec<Token<'_>> {
        let mut lexer = Lexer::new(data, 0, true);
        let mut out = Vec::new();
        while let Ok(token) = lexer.next_token() {
            out.push(token);
        }
        out
    }

    #[test]
    fn test_numbers_parse_signs_points_and_overflow() {
        assert_eq!(
            tokens(b"12 -7 +3 .5 -.25 4. --5 99999999999999999999"),
            vec![
                Token::Integer(12),
                Token::Integer(-7),
                Token::Integer(3),
                Token::Real(0.5),
                Token::Real(-0.25),
                Token::Real(4.0),
                Token::Integer(-5),
                Token::Real(1e20),
            ]
        );
    }

    #[test]
    fn test_minus_inside_a_number_ends_it() {
        assert_eq!(
            tokens(b"0.00-50 10-5.5 -10-5 10.5+50 10-x"),
            vec![
                Token::Real(0.0),
                Token::Integer(10),
                Token::Integer(-10),
                Token::Keyword(b"10.5+50"),
                Token::Keyword(b"10-x"),
            ]
        );
    }

    #[test]
    fn test_name_decodes_hex_escapes_and_keeps_bad_ones() {
        assert_eq!(tokens(b"/A#20B /C#zz"), vec![Token::Name(Name::from(b"A B")), Token::Name(Name::from(b"C#zz")),]);
    }

    #[test]
    fn test_literal_string_handles_nesting_escapes_and_line_ends() {
        let [Token::String(string)] = &tokens(b"(a(b)c\\)\\101\\\r\nd\r\ne\\q)")[..] else {
            panic!("expected one string");
        };
        assert_eq!(&string.bytes[..], b"a(b)c)Ad\neq");
    }

    #[test]
    fn test_hex_string_pads_odd_digit_and_skips_junk() {
        let [Token::String(string)] = &tokens(b"<48 65 6c6Cx6F7>")[..] else {
            panic!("expected one string");
        };
        assert_eq!(&string.bytes[..], b"Hello\x70");
    }

    #[test]
    fn test_comment_is_skipped() {
        assert_eq!(tokens(b"1 % comment\n2"), vec![Token::Integer(1), Token::Integer(2)]);
    }

    #[test]
    fn test_incomplete_window_asks_for_more_data() {
        let mut lexer = Lexer::new(b"123", 0, false);
        assert!(matches!(lexer.next_token(), Err(Error::UnexpectedEof(3))));
        let mut lexer = Lexer::new(b"(abc", 0, true);
        assert!(matches!(lexer.next_token(), Err(Error::UnexpectedEof(4))));
    }

    proptest! {
        #[test]
        fn test_lexer_never_panics(data in proptest::collection::vec(any::<u8>(), 0..256)) {
            let mut lexer = Lexer::new(&data, 0, true);
            for _ in 0..=data.len() {
                if lexer.next_token().is_err() {
                    break;
                }
            }
        }
    }
}
