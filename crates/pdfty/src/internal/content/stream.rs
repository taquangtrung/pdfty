//! Decoding the streams a page draws from.

use std::cell::Cell;

use crate::internal::core::error::FilterFailure;
use crate::internal::core::error::{Error, Result};
use crate::internal::core::filter::{decode, filter_steps};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object, Stream};
use bytes::Bytes;

// ========================================================================
// Decoding
// ========================================================================

/// The decoded data of a stream whose filters core can run, such as a
/// content stream or a lookup table. A stream that needs an image filter
/// is an error here.
pub(crate) fn decode_stream(store: &Store, stream: &Stream) -> Result<Bytes> {
    let mut dict = stream.dict.clone();
    resolve_filters(store, &mut dict)?;
    let decoded = decode(stream.data.clone(), &filter_steps(&dict)?, store.limits())?;
    match decoded.remaining.first() {
        None => Ok(decoded.data),
        Some(step) => Err(Error::filter(step.filter.name(), FilterFailure::WrongStream)),
    }
}

/// Decodes `stream` as [`decode_stream`] does, adding the bytes it makes
/// to `decoded`.
pub(crate) fn decode_counted(store: &Store, stream: &Stream, decoded: &Cell<usize>) -> Result<Bytes> {
    let data = decode_stream(store, stream)?;
    decoded.set(decoded.get().saturating_add(data.len()));
    Ok(data)
}

/// Resolves `/Filter` and `/DecodeParms` in `dict`, and the items of
/// either when it is an array, as they may be references, rarely.
pub(crate) fn resolve_filters(store: &Store, dict: &mut Dictionary) -> Result<()> {
    for key in [&b"Filter"[..], b"DecodeParms"] {
        let Some(value) = dict.get(key) else { continue };
        let resolved = match &*store.resolve(value)? {
            Object::Array(items) => {
                let items = items.iter().map(|item| Ok(Object::clone(&*store.resolve(item)?)));
                Object::Array(items.collect::<Result<_>>()?)
            }
            other => other.clone(),
        };
        dict.insert(key, resolved);
    }
    Ok(())
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use crate::internal::core::syntax::Name;

    use super::*;

    #[test]
    fn test_filter_array_of_references_decodes() {
        let mut store = Store::new(Limits::default());
        let name = store.insert(Object::Name(Name::from(b"ASCIIHexDecode")));
        let dict = Dictionary::from_iter([(Name::from(b"Filter"), Object::Array(vec![Object::Reference(name)]))]);
        let stream = Stream::new(dict, b"6869>".to_vec());
        assert_eq!(&decode_stream(&store, &stream).unwrap()[..], b"hi");
    }
}
