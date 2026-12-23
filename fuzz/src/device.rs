//! A device for the interpreter that draws no pixels.

use std::ops::ControlFlow;

use pdfty::device::{Device, ShowGlyph};

// ========================================================================
// GlyphDevice
// ========================================================================

/// Takes glyphs and drawing, so every path of the interpreter runs.
#[derive(Debug, Default)]
pub struct GlyphDevice {
    /// The glyphs shown, to keep the device honest.
    pub glyphs: usize,
}

impl Device for GlyphDevice {
    fn supports_glyphs(&self) -> bool {
        true
    }

    fn show_glyph(&mut self, _glyph: &ShowGlyph<'_>) -> ControlFlow<()> {
        self.glyphs += 1;
        ControlFlow::Continue(())
    }
}
