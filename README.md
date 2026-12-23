# PDFty

Nifty PDFs in pure Rust: read, render, extract text, edit and write.

**PDFty** is one library with one object model for the whole life of a document: open a file, read its structure, extract its text, draw its pages, change it, and save it. An edit is seen at once by every reader, the renderer included, and a save keeps everything it did not change byte for byte.

```rust
use pdfty::Document;
use pdfty::write::{SaveMode, SaveOptions};

let document = Document::open("in.pdf")?;
println!("{} pages", document.page_count()?);
let rewritten = document.save(SaveMode::FullRewrite, &SaveOptions::default())?;
std::fs::write("out.pdf", rewritten)?;
```

## What it does

- **Reads real files.** Cross-reference tables and streams, object streams, linearized files, and repair of broken files: bad offsets, wrong lengths, missing objects. Files are read in blocks as objects are asked for, so opening a large file and reading its first page touches a small part of it.
- **Decrypts and encrypts.** Reads RC4, AES-128 and AES-256; writes AES-128 and AES-256, with permissions.
- **Reads the document structure.** Pages, outline, links, named destinations, page labels, metadata, embedded files and portfolios.
- **Edits pages.** Add, remove, reorder, merge, split, rotate and crop.
- **Saves.** Incremental updates that keep signatures valid, and full rewrites with compression and object streams.
- **Extracts text.** Words, lines and blocks in reading order, each with its bounding box; search with match boxes; and selection, from a point on the page to the text and its highlight boxes.
- **Renders pages** to RGBA pixels: all PDF font types, images (JPEG 2000, JBIG2 and CCITT with `codecs`), shadings, patterns, transparency groups, soft masks, blend modes, ICC color profiles and optional content; a whole page, or any part of it at any scale.
- **Builds new documents** page by page: shaped text, paths, images, links and an outline.
- **Adds and edits annotations:** notes, free text, highlights, lines, shapes, ink, stamps and more, each with an appearance stream so every reader draws it the same.
- **Fills and flattens forms.** Text, choice, check box and radio fields.
- **Embeds fonts.** TrueType and OpenType, subset to the glyphs used.
- **Stays safe on hostile input.** No input makes it panic, hang or use memory without bound: every read runs under limits the caller can set, with a cancel flag. No `unsafe` code in the crate, and no C dependencies, so it builds anywhere Rust does, WebAssembly included.

## Features

The core (parsing, structure, page edits, saving, encryption) is always built. Features add the heavier parts. PDFty needs Rust 1.92 or newer.

| Feature | Adds |
|---|---|
| `content` | text extraction and search, the content interpreter, the `Device` trait |
| `standard-fonts` | substitutes for fonts a PDF names without embedding, about 290 KB |
| `render` | rendering to pixels; turns on `content` and `standard-fonts` |
| `codecs` | JPEG 2000, JBIG2 and CCITT images |
| `cjk-cmaps` | Adobe's predefined CJK CMaps, for text in CJK fonts that name their encoding, about 250 KB |
| `edit` | new documents built page by page, annotations with appearance streams, form filling and flattening, font embedding, subsetting and text shaping; turns on `content` |

```toml
[dependencies]
pdfty = { version = "0.1", features = ["render"] }
```

## Documentation

- [User guide](https://github.com/taquangtrung/pdfty/blob/main/docs/guide.md): the common tasks, with examples.
- [API documentation](https://docs.rs/pdfty).
- [Design](https://github.com/taquangtrung/pdfty/blob/main/docs/design.md): how PDFty is built and why.

## Command-line tool

```bash
cargo install pdfty-cli
pdfty inspect in.pdf
```

The `pdfty` command inspects, checks, rewrites, decrypts, encrypts, merges and splits files.

## Status

PDFty is at 0.1: the API may change between minor releases until 1.0. Signing and verifying signatures, redaction and tagged PDF are planned; see the [roadmap](https://github.com/taquangtrung/pdfty/blob/main/ROADMAP.md).

## License

PDFty's code is licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. The substitute fonts the `standard-fonts` feature bundles are under their own licenses: the standard 14 substitutes under BSD-3-Clause and the CJK Latin face under the SIL Open Font License 1.1; see `fonts/` in the crate. The CMaps the `cjk-cmaps` feature bundles are Adobe's, under BSD-3-Clause; see `cmaps/` in the crate. The press profile that gives CMYK colors is in the public domain (CC0 1.0); see `profiles/` in the crate.
