//! A page built from the input, drawn to a device that takes glyphs and
//! every kind of drawing: no input may panic, hang, or exceed the limits.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pdfty_fuzz::{GlyphDevice, Parts, draw};

fuzz_target!(|data: &[u8]| {
    let parts = Parts::split(data);
    draw(&parts, &mut GlyphDevice::default());
});
