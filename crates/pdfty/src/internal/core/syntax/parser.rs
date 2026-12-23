//! Parses objects from tokens.
//!
//! The parser reads direct objects and the header of an indirect object. It
//! never reads stream data itself: for a stream it returns where the data
//! starts, and [`super::reader`] reads the data through the data source.

use crate::internal::core::error::{Error, LimitKind, Result};
use crate::internal::core::limits::Limits;
use crate::internal::core::syntax::lexer::{Lexer, Token, is_whitespace};
use crate::internal::core::syntax::object::{Dictionary, Object, ObjectId};

// ========================================================================
// Data Structures
// ========================================================================

/// Parses objects from a window of bytes.
#[derive(Clone, Debug)]
pub(crate) struct Parser<'a> {
    lexer: Lexer<'a>,
    max_depth: u32,
    /// Whether `n g R` is a reference; content streams have none.
    references: bool,
}

/// An indirect object as far as the parser reads it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Indirect {
    pub(crate) body: IndirectBody,
    pub(crate) id: ObjectId,
}

/// What follows `n g obj`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum IndirectBody {
    Object(Object),
    Stream(StreamHeader),
}

/// A stream's dictionary and where its data starts.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StreamHeader {
    pub(crate) data_offset: u64,
    pub(crate) dict: Dictionary,
}

// ========================================================================
// Parser
// ========================================================================

impl<'a> Parser<'a> {
    /// A parser over `data`, which starts at file offset `base`.
    pub(crate) fn new(data: &'a [u8], base: u64, complete: bool, limits: &Limits) -> Self {
        Self { lexer: Lexer::new(data, base, complete), max_depth: limits.max_depth, references: true }
    }

    /// A parser over a whole decoded content stream, where an integer is
    /// never the start of a reference.
    #[cfg(feature = "content")]
    pub(crate) fn for_content(data: &'a [u8], limits: &Limits) -> Self {
        Self { lexer: Lexer::new(data, 0, true), max_depth: limits.max_depth, references: false }
    }

    #[cfg(feature = "content")]
    pub(crate) fn position(&self) -> usize {
        self.lexer.position()
    }

    pub(crate) fn lexer(&mut self) -> &mut Lexer<'a> {
        &mut self.lexer
    }

    // --------------------------------------------------------------------
    // Direct objects
    // --------------------------------------------------------------------

    /// Parses one direct object.
    pub(crate) fn parse_object(&mut self) -> Result<Object> {
        let token = self.lexer.next_token()?;
        self.parse_from_token(token, 0)
    }

    /// Parses the object that starts with `token`.
    pub(crate) fn parse_from_token(&mut self, token: Token<'a>, depth: u32) -> Result<Object> {
        match token {
            Token::ArrayStart => self.parse_array(depth + 1),
            Token::DictStart => Ok(Object::Dictionary(self.parse_dict(depth + 1)?)),
            Token::Integer(value) => self.parse_integer_or_reference(value),
            Token::Name(name) => Ok(Object::Name(name)),
            Token::Real(value) => Ok(Object::Real(value)),
            Token::String(string) => Ok(Object::String(string)),
            Token::Keyword(b"true") => Ok(Object::Boolean(true)),
            Token::Keyword(b"false") => Ok(Object::Boolean(false)),
            Token::Keyword(b"null") => Ok(Object::Null),
            Token::ArrayEnd | Token::DictEnd | Token::Keyword(_) => {
                Err(Error::syntax(self.lexer.offset(), "an object"))
            }
        }
    }

    fn check_depth(&self, depth: u32) -> Result<()> {
        Limits::check(LimitKind::Depth, u64::from(depth), u64::from(self.max_depth))
    }

    fn parse_array(&mut self, depth: u32) -> Result<Object> {
        self.check_depth(depth)?;
        let mut items = Vec::new();
        loop {
            match self.lexer.next_token()? {
                Token::ArrayEnd => return Ok(Object::Array(items)),
                token => items.push(self.parse_from_token(token, depth)?),
            }
        }
    }

    pub(crate) fn parse_dict_body(&mut self) -> Result<Dictionary> {
        self.parse_dict(1)
    }

    fn parse_dict(&mut self, depth: u32) -> Result<Dictionary> {
        self.check_depth(depth)?;
        let mut dict = Dictionary::new();
        loop {
            let key = match self.lexer.next_token()? {
                Token::DictEnd => return Ok(dict),
                Token::Name(name) => name,
                // A key that is not a name is skipped, as other readers do.
                Token::ArrayEnd
                | Token::ArrayStart
                | Token::DictStart
                | Token::Integer(_)
                | Token::Keyword(_)
                | Token::Real(_)
                | Token::String(_) => continue,
            };
            let value = match self.lexer.next_token()? {
                // A key with no value before ">>" reads as null, which is
                // the same as the key being absent.
                Token::DictEnd => return Ok(dict),
                token => self.parse_from_token(token, depth)?,
            };
            // `/Key null` is the same as the key being absent.
            if value != Object::Null {
                dict.insert(key, value);
            }
        }
    }

    fn parse_integer_or_reference(&mut self, first: i64) -> Result<Object> {
        if !self.references {
            return Ok(Object::Integer(first));
        }
        let start = self.lexer.position();
        match self.try_reference_tail(first) {
            Ok(Some(id)) => Ok(Object::Reference(id)),
            Ok(None) => {
                self.lexer.set_position(start);
                Ok(Object::Integer(first))
            }
            Err(error) => {
                self.lexer.set_position(start);
                // Only a cut-off window can change the answer; any other
                // failure means the integer stands alone.
                let window_cut_off = matches!(error, Error::UnexpectedEof(_)) && !self.lexer.is_complete();
                if window_cut_off { Err(error) } else { Ok(Object::Integer(first)) }
            }
        }
    }

    /// Reads `g R` after an integer, if it is there.
    fn try_reference_tail(&mut self, number: i64) -> Result<Option<ObjectId>> {
        let Token::Integer(generation) = self.lexer.next_token()? else {
            return Ok(None);
        };
        if self.lexer.next_token()? != Token::Keyword(b"R") {
            return Ok(None);
        }
        let (Ok(number), Ok(generation)) = (u32::try_from(number), u16::try_from(generation)) else {
            return Ok(None);
        };
        Ok(Some(ObjectId::new(number, generation)))
    }

    // --------------------------------------------------------------------
    // Indirect objects
    // --------------------------------------------------------------------

    /// Parses `n g obj` and the object after it.
    pub(crate) fn parse_indirect(&mut self) -> Result<Indirect> {
        let id = self.parse_object_header()?;
        let token = self.lexer.next_token()?;
        let object = match token {
            // An empty object, "n g obj endobj", is null.
            Token::Keyword(b"endobj") => return Ok(Indirect { body: IndirectBody::Object(Object::Null), id }),
            token => self.parse_from_token(token, 0)?,
        };
        let after_object = self.lexer.position();
        match self.lexer.next_token() {
            Ok(Token::Keyword(b"stream")) => {
                let Object::Dictionary(dict) = object else {
                    return Err(Error::syntax(self.lexer.offset(), "a stream dictionary"));
                };
                self.skip_stream_eol();
                Ok(Indirect { body: IndirectBody::Stream(StreamHeader { data_offset: self.lexer.offset(), dict }), id })
            }
            Err(error @ Error::UnexpectedEof(_)) if !self.lexer.is_complete() => Err(error),
            // A missing "endobj" is tolerated.
            Ok(_) | Err(_) => {
                self.lexer.set_position(after_object);
                Ok(Indirect { body: IndirectBody::Object(object), id })
            }
        }
    }

    /// Parses `n g obj` and returns the id.
    pub(crate) fn parse_object_header(&mut self) -> Result<ObjectId> {
        let offset = self.lexer.offset();
        let (Token::Integer(number), Token::Integer(generation), Token::Keyword(b"obj")) =
            (self.lexer.next_token()?, self.lexer.next_token()?, self.lexer.next_token()?)
        else {
            return Err(Error::syntax(offset, "'n g obj'"));
        };
        let (Ok(number), Ok(generation)) = (u32::try_from(number), u16::try_from(generation)) else {
            return Err(Error::syntax(offset, "an object number"));
        };
        Ok(ObjectId::new(number, generation))
    }

    /// Skips the end of line after `stream`: CRLF or LF, and leniently a lone
    /// CR or spaces before it.
    fn skip_stream_eol(&mut self) {
        let rest = self.lexer.remaining();
        let spaces = rest.iter().take_while(|&&b| b == b' ').count();
        let skip = match &rest[spaces..] {
            [b'\r', b'\n', ..] => spaces + 2,
            [b'\n' | b'\r', ..] => spaces + 1,
            _ => 0,
        };
        let pos = self.lexer.position();
        self.lexer.set_position(pos + skip);
    }
}

/// Whether `data` starts, after whitespace, with `keyword` as a whole token.
pub(crate) fn starts_with_keyword(data: &[u8], keyword: &[u8]) -> bool {
    let start = data.iter().take_while(|&&b| is_whitespace(b)).count();
    data[start..].starts_with(keyword)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::internal::core::syntax::object::Name;

    fn parse(data: &[u8]) -> Result<Object> {
        Parser::new(data, 0, true, &Limits::default()).parse_object()
    }

    #[test]
    fn test_reference_is_recognized_and_integers_are_not_merged() {
        assert_eq!(
            parse(b"[1 0 R 2 3 4]").unwrap(),
            Object::Array(vec![
                Object::Reference(ObjectId::new(1, 0)),
                Object::Integer(2),
                Object::Integer(3),
                Object::Integer(4),
            ])
        );
    }

    #[test]
    fn test_dict_drops_null_values_and_skips_bad_keys() {
        let dict = parse(b"<</A 1 /B null 5 /C /D>>").unwrap();
        let dict = dict.as_dict().unwrap();
        assert_eq!(dict.get(b"A"), Some(&Object::Integer(1)));
        assert_eq!(dict.get(b"B"), None);
        assert_eq!(dict.get(b"C"), Some(&Object::Name(Name::from(b"D"))));
    }

    #[test]
    fn test_depth_limit_stops_deep_nesting() {
        let limits = Limits { max_depth: 4, ..Limits::default() };
        let data = b"[[[[[1]]]]]";
        assert!(matches!(Parser::new(data, 0, true, &limits).parse_object(), Err(Error::Limit(_))));
    }

    #[test]
    fn test_integer_at_cut_window_asks_for_more_data() {
        let mut parser = Parser::new(b"[1 0", 0, false, &Limits::default());
        assert!(matches!(parser.parse_object(), Err(Error::UnexpectedEof(_))));
    }

    #[test]
    fn test_indirect_stream_header_skips_crlf() {
        let data = b"7 0 obj <</Length 3>> stream\r\nabc\nendstream endobj";
        let indirect = Parser::new(data, 100, true, &Limits::default()).parse_indirect().unwrap();
        assert_eq!(indirect.id, ObjectId::new(7, 0));
        let IndirectBody::Stream(header) = indirect.body else { panic!("expected a stream") };
        assert_eq!(header.data_offset, 100 + 30);
    }

    proptest! {
        #[test]
        fn test_parser_never_panics(data in proptest::collection::vec(any::<u8>(), 0..256)) {
            let _ = Parser::new(&data, 0, true, &Limits::default()).parse_indirect();
            let _ = parse(&data);
        }
    }
}
