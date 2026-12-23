//! Stream filters that the file's own structure needs.
//!
//! Core decodes Flate (with predictors), LZW, ASCIIHex, ASCII85 and
//! RunLength. A chain that reaches an image filter (DCT, JPX, JBIG2,
//! CCITTFax) stops there: [`Decoded::remaining`] holds the filters still to
//! run, for the content crate to finish.

mod ascii;
mod flate;
mod lzw;
mod predictor;
mod run_length;

use bytes::Bytes;

use crate::internal::core::error::{Error, FilterFailure, LimitKind, Result};
use crate::internal::core::limits::Limits;
use crate::internal::core::syntax::{Dictionary, Name, Object};

// ========================================================================
// Data Structures
// ========================================================================

/// A stream's data after the filters core can run.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    /// The decoded bytes.
    pub data: Bytes,
    /// Image filters still to run, in order.
    pub remaining: Vec<FilterStep>,
}

/// One filter of a stream's chain with its parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct FilterStep {
    /// Which filter.
    pub filter: Filter,
    /// Its `/DecodeParms`, empty when there are none.
    pub params: Dictionary,
}

/// A stream filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    /// `/ASCII85Decode`.
    Ascii85,
    /// `/ASCIIHexDecode`.
    AsciiHex,
    /// `/Crypt`: decryption already happened when the object was loaded.
    Crypt,
    /// `/FlateDecode`.
    Flate,
    /// An image filter that core does not run, by its full name.
    Image(Name),
    /// `/LZWDecode`.
    Lzw,
    /// `/RunLengthDecode`.
    RunLength,
}

// ========================================================================
// Filter
// ========================================================================

impl Filter {
    /// The filter for a `/Filter` name, accepting the abbreviations that
    /// inline images use.
    #[must_use]
    pub fn from_name(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"ASCII85Decode" | b"A85" => Self::Ascii85,
            b"ASCIIHexDecode" | b"AHx" => Self::AsciiHex,
            b"Crypt" => Self::Crypt,
            b"FlateDecode" | b"Fl" => Self::Flate,
            b"LZWDecode" | b"LZW" => Self::Lzw,
            b"RunLengthDecode" | b"RL" => Self::RunLength,
            b"DCTDecode" | b"DCT" => Self::Image(Name::from(b"DCTDecode")),
            b"CCITTFaxDecode" | b"CCF" => Self::Image(Name::from(b"CCITTFaxDecode")),
            b"JPXDecode" | b"JBIG2Decode" => Self::Image(Name::from(name)),
            _ => return None,
        })
    }

    /// The filter's full name, as `FlateDecode`.
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Self::Ascii85 => "ASCII85Decode".to_owned(),
            Self::AsciiHex => "ASCIIHexDecode".to_owned(),
            Self::Crypt => "Crypt".to_owned(),
            Self::Flate => "FlateDecode".to_owned(),
            Self::Image(name) => String::from_utf8_lossy(name.as_bytes()).into_owned(),
            Self::Lzw => "LZWDecode".to_owned(),
            Self::RunLength => "RunLengthDecode".to_owned(),
        }
    }
}

// ========================================================================
// Decoding
// ========================================================================

/// Reads the filter chain from a stream dictionary whose `/Filter` and
/// `/DecodeParms` are already resolved.
pub fn filter_steps(dict: &Dictionary) -> Result<Vec<FilterStep>> {
    let (names, chained): (Vec<&Object>, bool) = match dict.get(b"Filter") {
        None => return Ok(Vec::new()),
        Some(Object::Array(items)) => (items.iter().collect(), true),
        Some(single) => (vec![single], false),
    };
    // A single filter takes its parameters only from a dictionary, as
    // MuPDF and pdfium read them: an array of them there is passed over.
    let params: Vec<Option<&Object>> = match dict.get(b"DecodeParms").or_else(|| dict.get(b"DP")) {
        Some(Object::Array(items)) if chained => items.iter().map(Some).collect(),
        Some(Object::Array(_)) | None => Vec::new(),
        Some(single) => vec![Some(single)],
    };
    names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let name = name.as_name()?;
            let filter = Filter::from_name(name)
                .ok_or_else(|| Error::filter(String::from_utf8_lossy(name), FilterFailure::Unknown))?;
            let params = match params.get(index).copied().flatten() {
                Some(Object::Dictionary(params)) => params.clone(),
                Some(_) | None => Dictionary::new(),
            };
            Ok(FilterStep { filter, params })
        })
        .collect()
}

/// Runs the filters core supports over `data`, stopping at the first image
/// filter.
pub fn decode(data: Bytes, steps: &[FilterStep], limits: &Limits) -> Result<Decoded> {
    let mut data = data;
    for (index, step) in steps.iter().enumerate() {
        limits.check_cancelled()?;
        let decoded = match &step.filter {
            Filter::Ascii85 => ascii::decode_ascii85(&data, limits)?,
            Filter::AsciiHex => ascii::decode_ascii_hex(&data, limits)?,
            Filter::Crypt => continue,
            Filter::Flate => predictor::apply(flate::decode(&data, limits)?, &step.params, limits)?,
            Filter::Lzw => {
                let early_change = step.params.get(b"EarlyChange").and_then(|value| value.as_integer().ok()) != Some(0);
                predictor::apply(lzw::decode(&data, early_change, limits)?, &step.params, limits)?
            }
            Filter::RunLength => run_length::decode(&data, limits)?,
            Filter::Image(_) => return Ok(Decoded { data, remaining: steps[index..].to_vec() }),
        };
        data = Bytes::from(decoded);
    }
    Ok(Decoded { data, remaining: Vec::new() })
}

/// Fails if `len` decoded bytes would pass the limit.
pub(crate) fn check_output_size(len: usize, limits: &Limits) -> Result<()> {
    Limits::check(LimitKind::DecodedSize, len as u64, limits.max_decoded_size)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::core::syntax::Name;

    #[test]
    fn test_chain_stops_at_image_filter() {
        let mut dict = Dictionary::new();
        dict.insert(b"Filter", Object::Array(vec![Object::Name(Name::from(b"AHx")), Object::Name(Name::from(b"DCT"))]));
        let steps = filter_steps(&dict).unwrap();
        let decoded = decode(Bytes::from_static(b"FFD8>"), &steps, &Limits::default()).unwrap();
        assert_eq!(&decoded.data[..], b"\xFF\xD8");
        assert_eq!(
            decoded.remaining,
            vec![FilterStep { filter: Filter::Image(Name::from(b"DCTDecode")), params: Dictionary::new() }]
        );
    }

    #[test]
    fn test_single_filter_passes_over_an_array_of_parameters() {
        let mut params = Dictionary::new();
        params.insert(b"Predictor", Object::Integer(15));
        let steps = |filter: Object, params: Object| {
            let mut dict = Dictionary::new();
            dict.insert(b"Filter", filter);
            dict.insert(b"DecodeParms", params);
            filter_steps(&dict).unwrap().into_iter().map(|step| step.params).collect::<Vec<_>>()
        };
        let flate = Object::Name(Name::from(b"FlateDecode"));
        let listed = Object::Array(vec![Object::Dictionary(params.clone())]);
        assert_eq!(steps(flate.clone(), listed.clone()), [Dictionary::new()]);
        assert_eq!(steps(flate.clone(), Object::Dictionary(params.clone())), [params.clone()]);
        assert_eq!(steps(Object::Array(vec![flate]), listed), [params]);
    }
}
