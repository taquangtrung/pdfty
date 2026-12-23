//! Builds a two-page PDF with text, a drawing, an image, links and an
//! outline, with metadata and an attached file.
//!
//! `cargo run -p pdfty --features edit --example build_document -- FONT OUT.pdf`

use std::{env, fs};

use pdfty::edit::DocumentBuilder;
use pdfty::model::{Metadata, StandardFont, add_embedded_file, set_metadata};
use pdfty::write::{SaveMode, SaveOptions};

// ========================================================================
// Constants
// ========================================================================

/// A4, in points.
const PAGE: [f32; 2] = [595.0, 842.0];
const MARGIN: f32 = 72.0;
const TITLE_SIZE: f32 = 24.0;
const BODY_SIZE: f32 = 12.0;
/// The side of the gradient image, in pixels.
const IMAGE_SIDE: u32 = 64;

// ========================================================================
// Entry point
// ========================================================================

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let [_, font_path, out] = env::args().collect::<Vec<_>>().try_into().map_err(|_| "usage: FONT OUT.pdf")?;
    let [width, height] = PAGE;
    let mut builder = DocumentBuilder::new();
    let body = builder.embed_font(fs::read(font_path)?, 0)?;
    let title = builder.standard_font(StandardFont::HelveticaBold);
    // A gradient, red across and green down.
    let level = |step: u32| u8::try_from(step * u32::from(u8::MAX) / (IMAGE_SIDE - 1)).unwrap_or(u8::MAX);
    let rgba: Vec<u8> = (0..IMAGE_SIDE * IMAGE_SIDE)
        .flat_map(|index| [level(index % IMAGE_SIDE), level(index / IMAGE_SIDE), u8::MAX, u8::MAX])
        .collect();
    let image = builder.rgba_image(IMAGE_SIDE, IMAGE_SIDE, &rgba)?;
    let top = height - MARGIN;
    let caption = "Next page";
    let caption_width = builder.text_width(body, BODY_SIZE, caption);
    builder
        .add_page(width, height)
        .text(title, TITLE_SIZE, MARGIN, top, "Built with pdfty")
        .text(body, BODY_SIZE, MARGIN, top - 30.0, caption)
        .link_page(MARGIN, top - 34.0, caption_width, BODY_SIZE + 4.0, 1)
        .stroke_rgb([0.2, 0.4, 0.8])
        .line_width(2.0)
        .move_to(MARGIN, top - 44.0)
        .line_to(width - MARGIN, top - 44.0)
        .stroke()
        .image(image, MARGIN, top - 200.0, 128.0, 128.0);
    builder
        .add_page(width, height)
        .fill_rgb([0.8, 0.1, 0.1])
        .rect(MARGIN, top - 100.0, 100.0, 100.0)
        .fill()
        .fill_rgb([0.0, 0.0, 0.0])
        .text(body, BODY_SIZE, MARGIN, top - 120.0, "pdfty on the web")
        .link_uri(MARGIN, top - 124.0, 120.0, BODY_SIZE + 4.0, "https://crates.io/crates/pdfty");
    builder.add_outline_item("Start", 0);
    builder.add_outline_item("Second page", 1);
    let mut document = builder.finish()?;
    let metadata = Metadata { title: Some("Built with pdfty".to_owned()), ..Metadata::default() };
    set_metadata(document.store_mut(), &metadata)?;
    add_embedded_file(document.store_mut(), "notes.txt", b"Attached by pdfty.".to_vec(), None, Some("text/plain"))?;
    fs::write(out, document.save(SaveMode::FullRewrite, &SaveOptions::default())?)?;
    Ok(())
}
