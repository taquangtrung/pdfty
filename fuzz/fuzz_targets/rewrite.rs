//! Whatever opens and saves as a full rewrite must open again with the same
//! number of pages.
//!
//! Under the default limits, unlike the targets that draw, since those are
//! what an app opens a file with.

#![no_main]

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use pdfty::model::pages;
use pdfty::write::{SaveMode, SaveOptions, save};
use pdfty::{OpenOptions, Store};

fuzz_target!(|data: &[u8]| {
    let Ok(store) = Store::open(Bytes::copy_from_slice(data), OpenOptions::default()) else { return };
    let Ok(page_count) = pages(&store).map(|pages| pages.len()) else { return };
    let options = SaveOptions::default()
        .with_allow_invalidating_signatures(true)
        .with_object_streams(data.len().is_multiple_of(2));
    let Ok(saved) = save(&store, SaveMode::FullRewrite, &options) else { return };
    let reopened = Store::open(Bytes::from(saved), OpenOptions::default()).expect("a saved file must reopen");
    assert_eq!(pages(&reopened).expect("its pages must read").len(), page_count);
});
