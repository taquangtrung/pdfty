# PDFty user guide

This guide walks through the common tasks: opening a file, reading its pages and structure, extracting text, rendering pages, editing, and saving. Every example uses only the public API of the `pdfty` crate. The [API documentation](https://docs.rs/pdfty) lists every type and function.

## Installing

```toml
[dependencies]
pdfty = { version = "0.1", features = ["render"] }
```

The core of the crate (parsing, the object store, the document structure, editing pages, saving and encryption) is always built. Features add the heavier parts. PDFty needs Rust 1.92 or newer.

| Feature | Adds |
|---|---|
| (none) | parsing, repair, the object store, the document structure, page edits, saving, encryption |
| `content` | the content stream interpreter, text extraction and search, the `Device` trait |
| `standard-fonts` | built-in substitutes for the standard 14 fonts and for unembedded CJK fonts' Latin glyphs, about 290 KB |
| `render` | drawing pages to RGBA pixels; turns on `content` and `standard-fonts` |
| `codecs` | JPEG 2000, JBIG2 and CCITT images |
| `cjk-cmaps` | Adobe's predefined CJK CMaps, for text in CJK fonts that name their encoding, about 250 KB; turns on `content` |
| `edit` | building new documents page by page, adding and editing annotations with appearance streams, filling and flattening forms, and embedding TrueType and OpenType fonts subset to the glyphs used, with text shaped by their layout tables; turns on `content` |

A program that only extracts text needs `content`; one that draws needs `render`. Without `standard-fonts`, text that uses an unembedded font still extracts and advances correctly, from built-in widths, but has no glyph outlines to draw.

## Opening a file

[`Document`](https://docs.rs/pdfty/latest/pdfty/struct.Document.html) is the starting point.

```rust
use pdfty::Document;

let document = Document::open("report.pdf")?;
println!("{} pages", document.page_count()?);
```

`Document::open` reads the file in blocks as objects are asked for; it never loads the whole file first, so opening a large file and reading its first page reads only a small part of it. To open bytes already in memory, or to set options, use `from_bytes`:

```rust
use pdfty::{Document, OpenOptions};

let data = std::fs::read("secret.pdf")?;
let options = OpenOptions::default().with_password(Some(b"hunter2".to_vec()));
let document = Document::from_bytes(data, options)?;
```

A file that is encrypted with an empty user password, which is common, opens without a password. To read from somewhere else, such as an HTTP range client, implement the two-method [`DataSource`](https://docs.rs/pdfty/latest/pdfty/trait.DataSource.html) trait and pass it to `Document::open_with`.

## Broken and hostile files

Real PDFs are often damaged. By default PDFty reads leniently: it repairs what it can (a broken cross-reference table, a wrong stream length, a missing object) and records a warning instead of failing.

```rust
for warning in document.store().warnings() {
    eprintln!("repaired: {warning}");
}
```

`OpenOptions::default().with_strict(true)` turns every repair into an error instead, for a validator or for a program that must not act on a silently repaired file.

Every read runs under [`Limits`](https://docs.rs/pdfty/latest/pdfty/struct.Limits.html): caps on nesting depth, decoded stream sizes, image pixels, operators per page, cached bytes, and more. The defaults are safe for untrusted input. A server can lower them, and a tool that draws posters can raise them. `Limits` also carries a cancel flag that long operations check, so a caller can stop a slow file without killing a thread:

```rust
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use pdfty::{Document, Limits, OpenOptions};

let cancel = Arc::new(AtomicBool::new(false));
let limits = Limits::default().with_cancel(Some(cancel.clone()));
let document = Document::from_bytes(data, OpenOptions::default().with_limits(limits))?;
// Elsewhere: cancel.store(true, Ordering::Relaxed);
```

A cap that is reached, or a cancelled call, returns an `Error`; no input makes PDFty panic.

## Pages and document structure

```rust
use pdfty::model::{metadata, outline, page_label};

let store = document.store();
for (index, page) in document.pages()?.iter().enumerate() {
    let size = page.media_box(store)?;
    println!("page {} is {} x {} points", page_label(store, index)?, size.width(), size.height());
}
println!("title: {:?}", metadata(store)?.title);
for item in outline(store)? {
    println!("bookmark: {}", item.title);
}
```

The [`model`](https://docs.rs/pdfty/latest/pdfty/model/index.html) module also reads links, named destinations, page labels, embedded files and portfolios. Every object in the file is reachable too, untyped, through the store: `store.catalog()`, `store.get(id)` and `store.resolve(&object)`.

## Extracting text

With the `content` feature:

```rust
let page = document.page(0)?.expect("the file has a page");
let text = document.page_text(&page)?;
println!("{}", text.plain_text());
```

[`PageText`](https://docs.rs/pdfty/latest/pdfty/text/struct.PageText.html) holds blocks, lines and words in reading order, each with its bounding box, and each word with the box of every character. Search returns the boxes of every match, ready for highlighting:

```rust
for found in document.search_page(&page, "invoice", false)? {
    println!("{} at {:?}", found.text, found.boxes);
}
```

Text extraction never decodes an image or loads a glyph outline, so it stays fast on scanned and image-heavy pages.

## Rendering pages

With the `render` feature:

```rust
use pdfty::color::Rgba;
use pdfty::render::RenderOptions;

let options = RenderOptions { background: Rgba { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, dpi: 144.0 };
let bitmap = document.render_page(&page, &options)?;
// bitmap.data holds bitmap.width * bitmap.height RGBA pixels, four bytes each.
```

The renderer handles vector graphics, all PDF font types, images, shadings, patterns, transparency groups, soft masks, blend modes and optional content. The pixels are not premultiplied.

## Writing your own device

Rendering and text extraction are both devices: the interpreter walks a page and calls a [`Device`](https://docs.rs/pdfty/latest/pdfty/device/trait.Device.html). Implement the trait to receive what a page draws, for example to find where glyphs sit:

```rust
use std::ops::ControlFlow;

use pdfty::device::{Device, ShowGlyph, draw_page};
use pdfty::ops::Transform;

struct GlyphCounter {
    count: usize,
}

impl Device for GlyphCounter {
    fn supports_glyphs(&self) -> bool {
        true
    }

    fn show_glyph(&mut self, glyph: &ShowGlyph<'_>) -> ControlFlow<()> {
        if glyph.visible {
            self.count += 1;
        }
        ControlFlow::Continue(())
    }
}

let mut counter = GlyphCounter { count: 0 };
draw_page(document.store(), &page, Transform::IDENTITY, &mut counter)?;
println!("{} visible glyphs", counter.count);
```

Every method has a default, so a device overrides only what it needs. The `supports_*` methods tell the interpreter what to skip: a device that does not ask for images never has one decoded.

## Editing pages

Edits go into the document's store and are seen at once by every reader, including the renderer; nothing needs to be saved and reopened.

```rust
use pdfty::Document;
use pdfty::model::{append_pages, remove_pages, set_rotation};

let mut document = Document::open("in.pdf")?;
let appendix = Document::open("appendix.pdf")?;
remove_pages(document.store_mut(), &[0])?;
set_rotation(document.store_mut(), 0, 90)?;
append_pages(document.store_mut(), appendix.store(), &[0, 1])?;
```

`extract_pages` copies pages into a new document, which is how a file is split, and `reorder_pages` and `set_crop_box` do what their names say. Below the page level, `Store::insert`, `update` and `delete` change any object.

## Saving

```rust
use pdfty::write::{SaveMode, SaveOptions};

let bytes = document.save(SaveMode::Incremental, &SaveOptions::default())?;
std::fs::write("out.pdf", bytes)?;
```

An incremental save appends only what changed to the original bytes, so everything else stays byte for byte as it was and existing signatures stay valid. A full rewrite writes every reachable object afresh, and can compress streams and pack objects into object streams:

```rust
use pdfty::write::{SaveMode, SaveOptions};

let options = SaveOptions::default().with_compress_streams(true).with_object_streams(true);
let bytes = document.save(SaveMode::FullRewrite, &options)?;
```

A full rewrite of a signed file invalidates its signatures, so it returns an error unless `with_allow_invalidating_signatures(true)` is set. A file whose cross-reference table had to be repaired is saved as a full rewrite, with a warning.

## Encryption

PDFty reads files encrypted with RC4 (40 and 128 bits), AES-128 and AES-256, and writes AES-128 and AES-256:

```rust
use pdfty::write::{Encryption, EncryptionAlgorithm, Permissions, SaveMode, SaveOptions};

let encryption = Encryption::new(EncryptionAlgorithm::Aes256, b"user".to_vec(), b"owner".to_vec())
    .with_permissions(Permissions { print: false, ..Permissions::default() });
let options = SaveOptions::default().with_encryption(Some(encryption));
let bytes = document.save(SaveMode::FullRewrite, &options)?;
```

A full rewrite without `with_encryption` writes a decrypted copy. An incremental update keeps a file's encryption and encrypts what it adds with the file's key.

## Embedding fonts

With the `edit` feature, [`FontEmbedder`](https://docs.rs/pdfty/latest/pdfty/edit/struct.FontEmbedder.html) takes a TrueType or OpenType font, turns text into the codes a content stream shows, and writes the font into the document subset to the glyphs used:

```rust
use pdfty::edit::FontEmbedder;

let mut embedder = FontEmbedder::new(std::fs::read("NotoSans-Regular.ttf")?, 0)?;
let codes = embedder.encode("Hello, world");
let font = embedder.embed(document.store_mut())?;
// Reference `font` from a page's /Resources and show `codes` with Tj.
```

`examples/embed_font.rs` in the repository builds a whole page this way.

`encode` maps each character to the font's glyph for it. For kerning, ligatures and scripts such as Arabic or Devanagari, whose glyphs are not one per character in order, [`shape`](https://docs.rs/pdfty/latest/pdfty/edit/struct.FontEmbedder.html#method.shape) runs the text through the font's OpenType layout with [harfrust](https://crates.io/crates/harfrust) and returns the operators that show it at a size, with an `/ActualText` span where the glyphs alone would not extract as the text:

```rust
let shaped = embedder.shape("किताब", 12.0);
// Write `shaped.ops` between `BT /F1 12 Tf x y Td` and `ET`; the line is `shaped.width` wide.
```

## Building a new document

[`DocumentBuilder`](https://docs.rs/pdfty/latest/pdfty/edit/struct.DocumentBuilder.html), also behind `edit`, makes a document page by page: text in embedded or standard fonts, paths, JPEG and RGBA images, links and an outline. Text in an embedded font is shaped, and fonts are subset to the glyphs shown when the document is finished.

```rust
use pdfty::edit::DocumentBuilder;
use pdfty::model::StandardFont;
use pdfty::write::{SaveMode, SaveOptions};

let mut builder = DocumentBuilder::new();
let body = builder.embed_font(std::fs::read("NotoSans-Regular.ttf")?, 0)?;
let title = builder.standard_font(StandardFont::HelveticaBold);
builder
    .add_page(595.0, 842.0)
    .text(title, 24.0, 72.0, 760.0, "Report")
    .text(body, 11.0, 72.0, 730.0, "Built with PDFty.")
    .stroke_rgb([0.2, 0.4, 0.8])
    .line_width(1.5)
    .move_to(72.0, 720.0)
    .line_to(523.0, 720.0)
    .stroke()
    .link_uri(72.0, 726.0, 120.0, 14.0, "https://example.com");
builder.add_outline_item("Report", 0);
let document = builder.finish()?;
std::fs::write("report.pdf", document.save(SaveMode::FullRewrite, &SaveOptions::default())?)?;
```

[`text_width`](https://docs.rs/pdfty/latest/pdfty/edit/struct.DocumentBuilder.html#method.text_width) measures a string in a font, to place text.

## Annotations

[`annotations`](https://docs.rs/pdfty/latest/pdfty/model/fn.annotations.html) lists a page's annotations with their kind, area, text, author and color, and [`remove_annotation`](https://docs.rs/pdfty/latest/pdfty/model/fn.remove_annotation.html) takes one off its page with its pop-up.

With the `edit` feature, [`add_annotation`](https://docs.rs/pdfty/latest/pdfty/edit/fn.add_annotation.html) adds notes, free text, highlights, underlines, strike-outs, squiggles, lines, rectangles, ellipses, polygons, polylines, ink and stamps. Each gets an appearance stream, so every reader draws it the same:

```rust
use pdfty::edit::{AnnotationKind, NewAnnotation, add_annotation, set_annotation_contents};
use pdfty::model::Rect;

let line = Rect { x0: 72.0, x1: 300.0, y0: 700.0, y1: 714.0 };
let mut highlight = NewAnnotation::new(AnnotationKind::Highlight(vec![line]));
highlight.contents = Some("Check this figure".to_owned());
let id = add_annotation(document.store_mut(), 0, &highlight)?;
set_annotation_contents(document.store_mut(), id, Some("Figure checked"))?;
```

[`set_annotation_contents`](https://docs.rs/pdfty/latest/pdfty/edit/fn.set_annotation_contents.html) and [`set_annotation_color`](https://docs.rs/pdfty/latest/pdfty/edit/fn.set_annotation_color.html) change an annotation and draw it again; [`update_appearance`](https://docs.rs/pdfty/latest/pdfty/edit/fn.update_appearance.html) redraws one of these kinds from its dictionary, whoever made it.

## Forms

[`form_fields`](https://docs.rs/pdfty/latest/pdfty/model/fn.form_fields.html) lists a form's fields with their full name, kind, value and choices.

With the `edit` feature, [`set_field_value`](https://docs.rs/pdfty/latest/pdfty/edit/fn.set_field_value.html) sets a text, choice, check box or radio field and draws it again, and [`flatten_form`](https://docs.rs/pdfty/latest/pdfty/edit/fn.flatten_form.html) turns every field into plain page content and removes the form:

```rust
use pdfty::Document;
use pdfty::edit::{flatten_form, set_field_value};
use pdfty::model::form_fields;

let mut document = Document::open("form.pdf")?;
for field in form_fields(document.store())? {
    println!("{} ({:?}): {:?}", field.name, field.kind, field.value);
}
set_field_value(document.store_mut(), "applicant.name", "Ada Lovelace")?;
set_field_value(document.store_mut(), "agree", "Yes")?;
flatten_form(document.store_mut())?;
```

A check box or radio button takes one of the states in the field's `options`, or `Off`. A signature field cannot be set this way.

## Metadata and embedded files

[`set_metadata`](https://docs.rs/pdfty/latest/pdfty/model/fn.set_metadata.html) writes the title, author and the other fields to both the `/Info` dictionary and an XMP packet, so readers of either agree. [`add_embedded_file`](https://docs.rs/pdfty/latest/pdfty/model/fn.add_embedded_file.html) attaches a file, replacing one of the same name, and [`remove_embedded_file`](https://docs.rs/pdfty/latest/pdfty/model/fn.remove_embedded_file.html) takes it out:

```rust
use pdfty::model::{Metadata, add_embedded_file, set_metadata};

let metadata = Metadata { title: Some("Report".to_owned()), ..Metadata::default() };
set_metadata(document.store_mut(), &metadata)?;
add_embedded_file(document.store_mut(), "data.csv", std::fs::read("data.csv")?, Some("Source data"), Some("text/csv"))?;
```

## The command-line tool

`cargo install pdfty-cli` installs a `pdfty` command that inspects, checks, rewrites, decrypts, encrypts, merges and splits files. `pdfty --help` lists the commands.
