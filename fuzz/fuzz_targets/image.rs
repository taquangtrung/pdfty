//! An image whose encoded data is the whole input after ten choice bytes,
//! drawn to pixels, so each codec reads every byte the fuzzer adds: no
//! codec may panic, hang, or exceed the limits.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pdfty_fuzz::{Parts, rasterize};

fuzz_target!(|data: &[u8]| rasterize(&Parts::split_image(data)));
