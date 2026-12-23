//! A page built from the input, drawn to pixels: no input may panic, hang,
//! exceed the limits, or allocate past the pixel cap.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pdfty_fuzz::{Parts, rasterize};

fuzz_target!(|data: &[u8]| rasterize(&Parts::split(data)));
