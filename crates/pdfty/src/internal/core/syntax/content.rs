//! Tokens of a content stream: operands, operators and inline images.
//!
//! A content stream is a run of objects, each operator following its
//! operands. This layer only splits the stream; the content layer turns the
//! tokens into typed operators. Reading is lenient: a token that cannot be
//! read is reported as an error and reading goes on from the next byte, so
//! one bad byte never costs the rest of a page.

use crate::internal::core::error::{Error, Result};
use crate::internal::core::limits::Limits;
use crate::internal::core::syntax::lexer::{Token, is_whitespace};
use crate::internal::core::syntax::object::{Dictionary, Object};
use crate::internal::core::syntax::parser::Parser;

// ========================================================================
// Constants
// ========================================================================

const BEGIN_IMAGE: &[u8] = b"BI";
const IMAGE_DATA: &[u8] = b"ID";
const END_IMAGE: &[u8] = b"EI";

/// A carriage return and line feed, one end of line.
const CRLF: &[u8] = b"\r\n";

const BITS_PER_BYTE: usize = 8;

// ========================================================================
// Data Structures
// ========================================================================

/// Splits a decoded content stream into tokens.
#[derive(Clone, Debug)]
pub struct ContentLexer<'a> {
    data: &'a [u8],
    parser: Parser<'a>,
}

/// One token of a content stream.
#[derive(Clone, Debug, PartialEq)]
pub enum ContentToken<'a> {
    /// An image written inline, from `BI` to `EI`.
    InlineImage(InlineImage<'a>),
    /// An operand of the next operator.
    Operand(Object),
    /// An operator, such as `Tj` or `re`.
    Operator(&'a [u8]),
}

/// An inline image: its dictionary, with abbreviated keys as written, and
/// its still encoded data.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineImage<'a> {
    /// The encoded image data, between `ID` and `EI`.
    pub data: &'a [u8],
    /// The entries between `BI` and `ID`.
    pub dict: Dictionary,
}

// ========================================================================
// ContentLexer
// ========================================================================

impl<'a> ContentLexer<'a> {
    /// A lexer over a whole decoded content stream.
    #[must_use]
    pub fn new(data: &'a [u8], limits: &Limits) -> Self {
        Self { data, parser: Parser::for_content(data, limits) }
    }

    /// The byte offset of the next token in the stream.
    #[must_use]
    pub fn offset(&self) -> usize {
        self.parser.position()
    }

    fn next_token(&mut self) -> Option<Result<ContentToken<'a>>> {
        let lexer = self.parser.lexer();
        lexer.skip_whitespace();
        let start = lexer.position();
        if start >= self.data.len() {
            return None;
        }
        let token = match lexer.next_token() {
            Ok(token) => token,
            // A string that runs out of data would run out again from any
            // later byte: give up on the rest at once, so binary garbage
            // lexes in one pass instead of rescanning from every `(`.
            Err(error @ Error::UnexpectedEof(_)) => {
                lexer.set_position(self.data.len());
                return Some(Err(error));
            }
            Err(error) => return Some(Err(self.skip_after(start, error))),
        };
        let item = match token {
            Token::Keyword(BEGIN_IMAGE) => self.read_inline_image(),
            Token::Keyword(b"true") => Ok(ContentToken::Operand(Object::Boolean(true))),
            Token::Keyword(b"false") => Ok(ContentToken::Operand(Object::Boolean(false))),
            Token::Keyword(b"null") => Ok(ContentToken::Operand(Object::Null)),
            Token::Keyword(operator) => Ok(ContentToken::Operator(operator)),
            Token::ArrayEnd | Token::DictEnd => Err(Error::syntax(start as u64, "an operand or an operator")),
            token @ (Token::ArrayStart
            | Token::DictStart
            | Token::Integer(_)
            | Token::Name(_)
            | Token::Real(_)
            | Token::String(_)) => self.parser.parse_from_token(token, 0).map(ContentToken::Operand),
        };
        Some(item.map_err(|error| self.skip_after(start, error)))
    }

    /// Moves past the byte at `start` so reading can go on, and returns
    /// `error` for the caller to report.
    fn skip_after(&mut self, start: usize, error: Error) -> Error {
        self.parser.lexer().set_position(start + 1);
        error
    }

    /// Reads from after `BI` to after `EI`.
    fn read_inline_image(&mut self) -> Result<ContentToken<'a>> {
        let mut dict = Dictionary::new();
        loop {
            let offset = self.parser.lexer().position();
            match self.parser.lexer().next_token()? {
                Token::Keyword(IMAGE_DATA) => break,
                Token::Name(key) => {
                    let value = self.parser.parse_object()?;
                    dict.insert(key, value);
                }
                Token::ArrayEnd
                | Token::ArrayStart
                | Token::DictEnd
                | Token::DictStart
                | Token::Integer(_)
                | Token::Keyword(_)
                | Token::Real(_)
                | Token::String(_) => return Err(Error::syntax(offset as u64, "an inline image key or 'ID'")),
            }
        }
        // One white-space byte separates `ID` from the data, or a carriage
        // return and line feed, which MuPDF reads as one end of line.
        let lexer = self.parser.lexer();
        let mut start = lexer.position();
        if self.data.get(start..start + CRLF.len()) == Some(CRLF) {
            start += CRLF.len();
        } else if self.data.get(start).is_some_and(|&byte| is_whitespace(byte)) {
            start += 1;
        }
        let (data_end, resume) = self.inline_data_end(start, &dict);
        self.parser.lexer().set_position(resume);
        Ok(ContentToken::InlineImage(InlineImage { data: &self.data[start..data_end], dict }))
    }

    /// Where the data starting at `start` ends, and where reading resumes.
    /// A `/L` or `/Length` is trusted when an `EI` operator follows it;
    /// otherwise the data ends at the first `EI` with white space on both
    /// sides.
    fn inline_data_end(&self, start: usize, dict: &Dictionary) -> (usize, usize) {
        let stated = dict.get(b"L").or_else(|| dict.get(b"Length")).and_then(|length| length.as_integer().ok());
        let stated = stated.and_then(|length| usize::try_from(length).ok());
        for length in [stated, unfiltered_length(dict)].into_iter().flatten() {
            if let Some(end) = start.checked_add(length)
                && let Some(rest) = self.data.get(end..)
            {
                let gap = rest.iter().take_while(|&&byte| is_whitespace(byte)).count();
                if ends_image(&rest[gap..]) {
                    return (end, end + gap + END_IMAGE.len());
                }
            }
        }
        let mut at = start;
        while let Some(found) = self.data[at..].windows(END_IMAGE.len()).position(|window| window == END_IMAGE) {
            let ei = at + found;
            let before = ei > start && is_whitespace(self.data[ei - 1]);
            if before && ends_image(&self.data[ei..]) {
                return (ei - 1, ei + END_IMAGE.len());
            }
            at = ei + 1;
        }
        (self.data.len(), self.data.len())
    }
}

/// Whether an inline image with `dict` and `data`, written with white
/// space and `EI` after the data, needs its length stated with `/L` to read
/// back whole. The reader tries the stated length, then the one the size
/// implies, each where an `EI` follows it; a guess that is not the data's
/// length may land on an `EI` further on and swallow what lies between.
/// With no length to guess, the data must hold no `EI` the reader would
/// stop at.
#[must_use]
pub fn needs_stated_length(dict: &Dictionary, data: &[u8]) -> bool {
    let stated = dict.get(b"L").or_else(|| dict.get(b"Length")).and_then(|length| length.as_integer().ok());
    match (stated, unfiltered_length(dict)) {
        (Some(stated), _) => usize::try_from(stated).ok() != Some(data.len()),
        (None, Some(implied)) => implied != data.len(),
        (None, None) => contains_image_end(data),
    }
}

/// Whether `data` holds an `EI` with white space on both sides, the end of
/// the data counting as white space, which a reader would stop at.
fn contains_image_end(data: &[u8]) -> bool {
    data.windows(END_IMAGE.len()).enumerate().any(|(at, window)| {
        window == END_IMAGE
            && at > 0
            && is_whitespace(data[at - 1])
            && data.get(at + END_IMAGE.len()).is_none_or(|&byte| is_whitespace(byte))
    })
}

/// Whether `EI` stands at the start of `rest` as an operator, with white
/// space or the end of the stream after it, and not as the start of a
/// longer one, such as the `` `EI`` of a damaged stream.
fn ends_image(rest: &[u8]) -> bool {
    rest.starts_with(END_IMAGE) && rest.get(END_IMAGE.len()).is_none_or(|&byte| is_whitespace(byte))
}

/// The length of an inline image's data when it has no filter, from its
/// size, depth and color space, if those are plain enough to tell.
fn unfiltered_length(dict: &Dictionary) -> Option<usize> {
    let get = |short: &[u8], full: &[u8]| dict.get(short).or_else(|| dict.get(full));
    if get(b"F", b"Filter").is_some() {
        return None;
    }
    let number =
        |short: &[u8], full: &[u8]| get(short, full)?.as_integer().ok().and_then(|value| usize::try_from(value).ok());
    let (width, height) = (number(b"W", b"Width")?, number(b"H", b"Height")?);
    let mask = matches!(get(b"IM", b"ImageMask"), Some(Object::Boolean(true)));
    let (components, bits) = if mask {
        (1, 1)
    } else {
        let space = get(b"CS", b"ColorSpace")?;
        // An Indexed array's samples are one index each.
        let family = if let Object::Array(items) = space { items.first()? } else { space }.as_name().ok()?;
        let components = match family {
            b"G" | b"DeviceGray" | b"I" | b"Indexed" => 1,
            b"RGB" | b"DeviceRGB" => 3,
            b"CMYK" | b"DeviceCMYK" => 4,
            _ => return None,
        };
        (components, number(b"BPC", b"BitsPerComponent")?)
    };
    let row = width.checked_mul(components)?.checked_mul(bits)?.div_ceil(BITS_PER_BYTE);
    row.checked_mul(height)
}

impl<'a> Iterator for ContentLexer<'a> {
    type Item = Result<ContentToken<'a>>;

    /// The next token, or `None` at the end of the stream. After an error,
    /// the next call goes on from the byte after the one that failed.
    fn next(&mut self) -> Option<Self::Item> {
        self.next_token()
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(data: &[u8]) -> Vec<Result<ContentToken<'_>>> {
        ContentLexer::new(data, &Limits::default()).collect()
    }

    fn operator(name: &[u8]) -> ContentToken<'_> {
        ContentToken::Operator(name)
    }

    #[test]
    fn test_integers_never_become_references() {
        let found: Vec<_> = tokens(b"0 0 R 1 2 re").into_iter().map(Result::unwrap).collect();
        assert_eq!(
            found,
            [
                ContentToken::Operand(Object::Integer(0)),
                ContentToken::Operand(Object::Integer(0)),
                operator(b"R"),
                ContentToken::Operand(Object::Integer(1)),
                ContentToken::Operand(Object::Integer(2)),
                operator(b"re"),
            ]
        );
    }

    #[test]
    fn test_inline_image_data_may_contain_ei() {
        let found = tokens(b"BI /W 2 /H 1 ID \x00EIx\xff EI Q");
        let Ok(ContentToken::InlineImage(image)) = &found[0] else { panic!("{found:?}") };
        assert_eq!(image.data, b"\x00EIx\xff");
        assert_eq!(image.dict.get(b"W"), Some(&Object::Integer(2)));
        assert_eq!(found[1].as_ref().unwrap(), &operator(b"Q"));
    }

    #[test]
    fn test_unfiltered_inline_image_length_comes_from_its_size() {
        // Six bytes of RGB, with " EI " inside them.
        let found = tokens(b"BI /W 2 /H 1 /BPC 8 /CS /RGB ID  EI xy\nEI Q");
        let Some(Ok(ContentToken::InlineImage(image))) = found.first() else { panic!("{found:?}") };
        assert_eq!(image.data, b" EI xy");
        assert!(matches!(found.get(1), Some(Ok(ContentToken::Operator(name))) if *name == b"Q"));
        // Eight 4-bit indexes take four bytes, " EI ".
        let found = tokens(b"BI /W 8 /H 1 /BPC 4 /CS [/I /RGB 1 <000000FFFFFF>] ID  EI \nEI Q");
        let Some(Ok(ContentToken::InlineImage(image))) = found.first() else { panic!("{found:?}") };
        assert_eq!(image.data, b" EI ");
    }

    #[test]
    fn test_inline_image_data_starts_after_a_crlf() {
        let found = tokens(b"BI /W 1 /H 1 /F /DCT ID\r\n\xff\xd8 EI Q");
        let Some(Ok(ContentToken::InlineImage(image))) = found.first() else { panic!("no image: {found:?}") };
        assert_eq!(image.data, b"\xff\xd8");
    }

    #[test]
    fn test_inline_image_length_is_trusted() {
        let found = tokens(b"BI /L 4 ID a EI\nEI Q");
        let Ok(ContentToken::InlineImage(image)) = &found[0] else { panic!("{found:?}") };
        assert_eq!(image.data, b"a EI");
        assert_eq!(found[1].as_ref().unwrap(), &operator(b"Q"));
    }

    #[test]
    fn test_inline_image_ends_at_an_ei_that_is_an_operator() {
        // Fifteen bytes written for an image of twenty: by the size, the
        // `EI` after them is data, but the next `EI` starts a longer
        // operator, so it cannot end the image.
        let found = tokens(b"BI /W 1 /H 2 /CS /G /BPC 80 ID \t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\nEI\n`EI\xff Q");
        let Some(Ok(ContentToken::InlineImage(image))) = found.first() else { panic!("{found:?}") };
        assert_eq!(image.data, b"\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t");
        assert!(matches!(found.get(1), Some(Ok(ContentToken::Operator(name))) if *name == b"`EI\xff"));
        assert!(matches!(found.get(2), Some(Ok(ContentToken::Operator(name))) if *name == b"Q"));
    }

    #[test]
    fn test_unterminated_string_ends_the_stream() {
        // Without giving up at the first, each `(` would rescan the rest.
        let data = [b"1 0 0 RG ".as_slice(), &b"((x".repeat(20_000)].concat();
        let tokens = tokens(&data);
        assert_eq!(tokens.len(), 5, "{:?}", &tokens[..tokens.len().min(8)]);
        assert!(tokens[4].is_err());
    }

    #[test]
    fn test_bad_byte_is_reported_and_skipped() {
        let found = tokens(b"1 ) 2 m");
        assert_eq!(found.len(), 4);
        assert!(found[1].is_err());
        assert_eq!(found[2].as_ref().unwrap(), &ContentToken::Operand(Object::Integer(2)));
        assert_eq!(found[3].as_ref().unwrap(), &operator(b"m"));
    }
}
