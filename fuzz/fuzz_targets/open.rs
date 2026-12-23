//! Opens arbitrary bytes as a PDF, then reads every object and every page.
//!
//! Under the default limits, unlike the targets that draw, since those are
//! what an app opens a file with.

#![no_main]

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use pdfty::model::pages;
use pdfty::{OpenOptions, Store};

fuzz_target!(|data: &[u8]| {
    let Ok(store) = Store::open(Bytes::copy_from_slice(data), OpenOptions::default()) else { return };
    for id in store.object_ids() {
        let _ = store.get(id);
    }
    if let Ok(pages) = pages(&store) {
        for page in pages {
            let _ = page.media_box(&store);
        }
    }
});
