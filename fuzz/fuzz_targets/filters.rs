//! Every filter chain decodes arbitrary bytes under hostile parameters
//! without panicking, hanging, or decoding past the limits.

#![no_main]

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use pdfty::Limits;
use pdfty::filter::{decode, filter_steps};
use pdfty::{Dictionary, Name, Object};

/// The filters core runs itself, by the input's choice.
const FILTERS: [&[u8]; 6] =
    [b"FlateDecode", b"LZWDecode", b"RunLengthDecode", b"ASCIIHexDecode", b"ASCII85Decode", b"Crypt"];

fuzz_target!(|data: &[u8]| {
    let Some((&choice, rest)) = data.split_first() else { return };
    let (encoded, parms) = rest.split_at(rest.len() / 2);
    let byte = |index: usize| i64::from(parms.get(index).copied().unwrap_or(0));
    let predictors = Dictionary::from_iter([
        (Name::from(b"BitsPerComponent"), Object::Integer(1 + byte(0) % 16)),
        (Name::from(b"Colors"), Object::Integer(1 + byte(1) % 8)),
        (Name::from(b"Columns"), Object::Integer(1 + byte(2) % 64)),
        (Name::from(b"EarlyChange"), Object::Integer(byte(3) % 2)),
        (Name::from(b"Predictor"), Object::Integer(byte(4) % 16)),
    ]);
    let dict = Dictionary::from_iter([
        (
            Name::from(b"DecodeParms"),
            Object::Array(vec![Object::Dictionary(predictors), Object::Dictionary(Dictionary::new())]),
        ),
        (
            Name::from(b"Filter"),
            Object::Array(vec![
                Object::Name(Name::from(FILTERS[usize::from(choice) % FILTERS.len()])),
                Object::Name(Name::from(FILTERS[usize::from(choice / 6) % FILTERS.len()])),
            ]),
        ),
    ]);
    let Ok(steps) = filter_steps(&dict) else { return };
    let limits = Limits::default().with_max_decoded_size(1 << 20);
    let _ = decode(Bytes::copy_from_slice(encoded), &steps, &limits);
});
