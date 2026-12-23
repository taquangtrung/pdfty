//! Writes a one-page PDF showing a line of text in an embedded font.
//!
//! `cargo run -p pdfty --features edit --example embed_font -- FONT TEXT OUT.pdf`

use std::fmt::Write as _;
use std::{env, fs};

use pdfty::edit::FontEmbedder;
use pdfty::write::{SaveMode, SaveOptions, save};
use pdfty::{Dictionary, Name, Object, Stream};
use pdfty::{Limits, Store};

// ========================================================================
// Constants
// ========================================================================

const FONT_SIZE: f64 = 24.0;
const MARGIN: f64 = 36.0;
const PAGE_HEIGHT: f64 = 100.0;

// ========================================================================
// Entry point
// ========================================================================

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let [_, font_path, text, out] =
        env::args().collect::<Vec<_>>().try_into().map_err(|_| "usage: FONT TEXT OUT.pdf")?;
    let mut store = Store::new(Limits::default());
    let mut embedder = FontEmbedder::new(fs::read(font_path)?, 0)?;
    let width = embedder.text_width(&text) * FONT_SIZE + 2.0 * MARGIN;
    let hex = embedder.encode(&text).iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02X}");
        hex
    });
    let font = embedder.embed(&mut store)?;
    let content = format!("BT /F1 {FONT_SIZE} Tf {MARGIN} {MARGIN} Td <{hex}> Tj ET");
    let content = store.insert(Object::Stream(Stream::new(Dictionary::new(), content)));
    let fonts = Dictionary::from_iter([(Name::from(b"F1"), Object::Reference(font))]);
    let resources = Dictionary::from_iter([(Name::from(b"Font"), Object::Dictionary(fonts))]);
    let pages = store.catalog()?.as_dict()?.get(b"Pages").and_then(Object::as_reference).ok_or("no page tree")?;
    let page = store.insert(Object::Dictionary(Dictionary::from_iter([
        (Name::from(b"Type"), Object::Name(Name::from(b"Page"))),
        (Name::from(b"Parent"), Object::Reference(pages)),
        (Name::from(b"MediaBox"), Object::Array([0.0, 0.0, width, PAGE_HEIGHT].map(Object::Real).to_vec())),
        (Name::from(b"Resources"), Object::Dictionary(resources)),
        (Name::from(b"Contents"), Object::Reference(content)),
    ])));
    let mut tree = store.get(pages)?.as_dict()?.clone();
    tree.insert(b"Kids", Object::Array(vec![Object::Reference(page)]));
    tree.insert(b"Count", Object::Integer(1));
    store.update(pages, Object::Dictionary(tree));
    fs::write(out, save(&store, SaveMode::FullRewrite, &SaveOptions::default())?)?;
    Ok(())
}
