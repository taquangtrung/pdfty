//! Object streams: many objects compressed together in one stream.

use bytes::Bytes;

use crate::internal::core::error::{Error, Result};
use crate::internal::core::filter;
use crate::internal::core::limits::Limits;
use crate::internal::core::syntax::lexer::Token;
use crate::internal::core::syntax::object::{Object, Stream};
use crate::internal::core::syntax::parser::Parser;

// ========================================================================
// Data Structures
// ========================================================================

/// A decoded object stream and where each object in it starts.
#[derive(Clone, Debug)]
pub(crate) struct ObjectStream {
    data: Bytes,
    members: Vec<Member>,
}

/// One object of an object stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Member {
    pub(crate) number: u32,
    /// Offset from the start of the decoded data.
    pub(crate) offset: usize,
}

// ========================================================================
// ObjectStream
// ========================================================================

impl ObjectStream {
    /// The decoded bytes the stream holds.
    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    /// Decodes `stream` and reads its header of object numbers and offsets.
    pub(crate) fn parse(stream: &Stream, limits: &Limits) -> Result<Self> {
        let invalid = || Error::syntax(0, "an object stream header");
        let integer = |key: &[u8]| {
            stream
                .dict
                .get(key)
                .ok_or_else(invalid)?
                .as_integer()
                .and_then(|value| usize::try_from(value).map_err(|_| invalid()))
        };
        let count = integer(b"N")?;
        let first = integer(b"First")?;
        let decoded = filter::decode(stream.data.clone(), &filter::filter_steps(&stream.dict)?, limits)?;
        if !decoded.remaining.is_empty() || first > decoded.data.len() {
            return Err(invalid());
        }
        let header = &decoded.data[..first];
        let mut parser = Parser::new(header, 0, true, limits);
        let mut members = Vec::new();
        // /N may overstate the count; stop where the header ends.
        for _ in 0..count {
            let (Ok(Token::Integer(number)), Ok(Token::Integer(offset))) =
                (parser.lexer().next_token(), parser.lexer().next_token())
            else {
                break;
            };
            let (Ok(number), Ok(offset)) = (u32::try_from(number), usize::try_from(offset)) else { break };
            members.push(Member { number, offset: first.saturating_add(offset) });
        }
        Ok(Self { data: decoded.data, members })
    }

    pub(crate) fn members(&self) -> &[Member] {
        &self.members
    }

    /// Parses the object at `index`.
    pub(crate) fn object_at(&self, index: usize, limits: &Limits) -> Result<Object> {
        let member = self.members.get(index).ok_or_else(|| Error::syntax(0, "an object stream index"))?;
        let data = self.data.get(member.offset..).ok_or_else(|| Error::syntax(0, "an object stream offset"))?;
        Parser::new(data, 0, true, limits).parse_object()
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::core::syntax::object::Dictionary;

    #[test]
    fn test_members_are_found_by_offset() {
        let mut dict = Dictionary::new();
        dict.insert(b"N", 2);
        dict.insert(b"First", 10);
        let stream = Stream::new(dict, &b"11 0 12 9 <</A 1>> [2 3]"[..]);
        let parsed = ObjectStream::parse(&stream, &Limits::default()).unwrap();
        assert_eq!(parsed.members(), &[Member { number: 11, offset: 10 }, Member { number: 12, offset: 19 }]);
        assert_eq!(parsed.object_at(1, &Limits::default()).unwrap(), Object::Array(vec![2.into(), 3.into()]));
    }
}
