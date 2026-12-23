//! A font built from the input, its program and its CMaps at fixed places,
//! shown on a page: no font kind's parser may panic, hang, or exceed the
//! limits.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pdfty_fuzz::{GlyphDevice, Parts, draw};

fuzz_target!(|data: &[u8]| {
    draw(&Parts::split_font(data), &mut GlyphDevice::default());
});
