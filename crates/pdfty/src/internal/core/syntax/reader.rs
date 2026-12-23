//! Reads whole indirect objects, streams included, through a data source.
//!
//! An object is parsed from a window that starts small and doubles while the
//! parser runs out of data, so only the bytes of the object are read. Stream
//! data is read by its `/Length`; when the length is wrong, the end is found
//! by searching for `endstream`.

use bytes::Bytes;

use crate::internal::core::error::{Diagnostics, Error, Result, Warning};
use crate::internal::core::limits::Limits;
use crate::internal::core::source::DataSource;
use crate::internal::core::syntax::lexer::is_eol;
use crate::internal::core::syntax::object::{Object, ObjectId, Stream};
use crate::internal::core::syntax::parser::{Indirect, IndirectBody, Parser, StreamHeader, starts_with_keyword};

// ========================================================================
// Constants
// ========================================================================

const ENDOBJ: &[u8] = b"endobj";
const ENDSTREAM: &[u8] = b"endstream";
const INITIAL_WINDOW: usize = 1024;
const SEARCH_CHUNK: usize = 64 * 1024;
const STREAM_TAIL_WINDOW: usize = 64;

// ========================================================================
// Data Structures
// ========================================================================

/// Reads objects from a data source under a set of limits.
#[derive(Clone, Copy)]
pub(crate) struct ObjectReader<'s> {
    pub(crate) diagnostics: &'s Diagnostics,
    pub(crate) limits: &'s Limits,
    pub(crate) source: &'s dyn DataSource,
}

/// An indirect object read from the file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct IndirectObject {
    pub(crate) id: ObjectId,
    pub(crate) object: Object,
}

// ========================================================================
// ObjectReader
// ========================================================================

impl ObjectReader<'_> {
    /// Runs `parse` on a window at `offset`, growing the window while the
    /// parser runs out of data.
    pub(crate) fn with_window<T>(&self, offset: u64, parse: impl FnMut(&mut Parser<'_>) -> Result<T>) -> Result<T> {
        self.with_window_of(offset, INITIAL_WINDOW, parse)
    }

    /// [`Self::with_window`] starting from a window of `initial` bytes, for
    /// a caller that knows roughly how much it needs.
    pub(crate) fn with_window_of<T>(
        &self,
        offset: u64,
        initial: usize,
        mut parse: impl FnMut(&mut Parser<'_>) -> Result<T>,
    ) -> Result<T> {
        let size = self.source.size();
        let mut data = self.source.read_at(offset, initial.max(INITIAL_WINDOW))?;
        loop {
            self.limits.check_cancelled()?;
            let complete = offset + data.len() as u64 >= size;
            let mut parser = Parser::new(&data, offset, complete, self.limits);
            match parse(&mut parser) {
                Err(Error::UnexpectedEof(_)) if !complete => {
                    // Read only the bytes after the window, doubling it.
                    let more = self.source.read_at(offset + data.len() as u64, data.len().max(INITIAL_WINDOW))?;
                    let mut grown = Vec::with_capacity(data.len() + more.len());
                    grown.extend_from_slice(&data);
                    grown.extend_from_slice(&more);
                    data = Bytes::from(grown);
                }
                result => return result,
            }
        }
    }

    /// Reads the indirect object at `offset`. `resolve_length` gives the value
    /// of a `/Length` that is a reference.
    #[expect(clippy::redundant_closure_for_method_calls, reason = "the method path ties the parser to one lifetime")]
    pub(crate) fn read_indirect(
        &self,
        offset: u64,
        resolve_length: &dyn Fn(ObjectId) -> Option<i64>,
    ) -> Result<IndirectObject> {
        let Indirect { body, id } = self.with_window(offset, |parser| parser.parse_indirect())?;
        let object = match body {
            IndirectBody::Object(object) => object,
            IndirectBody::Stream(header) => {
                let length = match header.dict.get(b"Length") {
                    Some(Object::Integer(length)) => Some(*length),
                    Some(Object::Reference(id)) => resolve_length(*id),
                    Some(_) | None => None,
                };
                let data = self.read_stream_data(&header, length.and_then(|length| u64::try_from(length).ok()))?;
                Object::Stream(Stream { data, dict: header.dict })
            }
        };
        Ok(IndirectObject { id, object })
    }

    fn read_stream_data(&self, header: &StreamHeader, length: Option<u64>) -> Result<Bytes> {
        let start = header.data_offset;
        if let Some(length) = length.filter(|length| start.saturating_add(*length) <= self.source.size()) {
            let tail = self.source.read_at(start + length, STREAM_TAIL_WINDOW)?;
            let ends_stream = starts_with_keyword(&tail, ENDSTREAM);
            if ends_stream || starts_with_keyword(&tail, ENDOBJ) {
                if !ends_stream {
                    self.diagnostics.report(Warning::MissingEndstream(start))?;
                }
                let length = usize::try_from(length).map_err(|_| Error::syntax(start, "a stream length"))?;
                return self.source.read_at(start, length);
            }
        }
        self.diagnostics.report(Warning::WrongStreamLength(start))?;
        // The stream ends at `endstream`, or at `endobj` if that comes
        // first: a misspelled `endstream` must not swallow the objects
        // after it.
        let end = match (self.find_keyword(start, ENDSTREAM)?, self.find_keyword(start, ENDOBJ)?) {
            (Some(end), Some(object_end)) if end < object_end => end,
            (Some(end), None) => end,
            (_, Some(object_end)) => {
                self.diagnostics.report(Warning::MissingEndstream(start))?;
                object_end
            }
            (None, None) => return Err(Error::syntax(start, "'endstream'")),
        };
        let mut data = self.source.read_at(start, usize::try_from(end - start).unwrap_or(usize::MAX))?;
        // The end of line before "endstream" is not part of the data.
        let trimmed = data.iter().rev().take(2).take_while(|&&b| is_eol(b)).count();
        data.truncate(data.len() - trimmed);
        Ok(data)
    }

    /// Finds the offset of the next `endstream` at or after `start`.
    /// The offset of the first `keyword` at or after `start`.
    fn find_keyword(&self, start: u64, keyword: &[u8]) -> Result<Option<u64>> {
        let overlap = keyword.len() as u64;
        let mut chunk_start = start;
        while chunk_start < self.source.size() {
            self.limits.check_cancelled()?;
            let chunk = self.source.read_at(chunk_start, SEARCH_CHUNK)?;
            if let Some(found) = chunk.windows(keyword.len()).position(|window| window == keyword) {
                return Ok(Some(chunk_start + found as u64));
            }
            if chunk.len() < SEARCH_CHUNK {
                break;
            }
            chunk_start += SEARCH_CHUNK as u64 - overlap;
        }
        Ok(None)
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn read(data: &'static [u8], diagnostics: &Diagnostics) -> Result<IndirectObject> {
        let source = Bytes::from_static(data);
        let limits = Limits::default();
        let reader = ObjectReader { diagnostics, limits: &limits, source: &source };
        reader.read_indirect(0, &|_| Some(3))
    }

    #[test]
    fn test_stream_with_right_length_is_read_without_warning() {
        let diagnostics = Diagnostics::default();
        let object = read(b"1 0 obj <</Length 2 0 R>> stream\nabc\nendstream endobj", &diagnostics).unwrap();
        assert_eq!(&object.object.as_stream().unwrap().data[..], b"abc");
        assert_eq!(diagnostics.warnings(), []);
    }

    #[test]
    fn test_stream_with_wrong_length_is_found_by_search() {
        let diagnostics = Diagnostics::default();
        let object = read(b"1 0 obj <</Length 99>> stream\nabcdef\r\nendstream endobj", &diagnostics).unwrap();
        assert_eq!(&object.object.as_stream().unwrap().data[..], b"abcdef");
        assert_eq!(diagnostics.warnings(), vec![Warning::WrongStreamLength(30)]);
    }

    #[test]
    fn test_wrong_length_fails_in_strict_mode() {
        let diagnostics = Diagnostics::new(true, 0);
        let result = read(b"1 0 obj <</Length 1>> stream\nabcdef\nendstream endobj", &diagnostics);
        assert!(matches!(result, Err(Error::Strict(Warning::WrongStreamLength(_)))));
    }

    #[test]
    fn test_misspelled_endstream_stops_at_endobj() {
        let diagnostics = Diagnostics::default();
        let object = read(
            b"1 0 obj <</Length 0>> stream\nabc\nendsteam\nendobj 2 0 obj <<>> stream\nxyz\nendstream endobj",
            &diagnostics,
        )
        .unwrap();
        let Object::Stream(stream) = object.object else { panic!("{:?}", object.object) };
        assert_eq!(&stream.data[..], b"abc\nendsteam");
    }

    #[test]
    fn test_stream_without_endstream_ends_at_endobj() {
        let diagnostics = Diagnostics::default();
        let right = read(
            b"1 0 obj <</Length 3>> stream
abc
         endobj",
            &diagnostics,
        )
        .unwrap();
        assert_eq!(&right.object.as_stream().unwrap().data[..], b"abc");
        assert_eq!(diagnostics.warnings(), vec![Warning::MissingEndstream(29)]);
        let wrong = read(
            b"1 0 obj <</Length 99>> stream
abc
endobj",
            &diagnostics,
        )
        .unwrap();
        assert_eq!(&wrong.object.as_stream().unwrap().data[..], b"abc");
    }

    #[test]
    fn test_object_larger_than_first_window_is_read() {
        let mut data = b"5 0 obj [".to_vec();
        data.extend(std::iter::repeat_n(b"1 ".as_slice(), 5000).flatten());
        data.extend(b"] endobj");
        let source = Bytes::from(data);
        let limits = Limits::default();
        let diagnostics = Diagnostics::default();
        let reader = ObjectReader { diagnostics: &diagnostics, limits: &limits, source: &source };
        let object = reader.read_indirect(0, &|_| None).unwrap();
        assert_eq!(object.object.as_array().unwrap().len(), 5000);
    }
}
