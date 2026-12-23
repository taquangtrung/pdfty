# PDFty design

How PDFty is built and why. The [user guide](guide.md) covers using it; the [roadmap](../ROADMAP.md) has the scope, and the [plan](../PLAN.md) the phases and the status. Each decision below says what was chosen, what was rejected and why, and what would make it worth revisiting.

## Layers

PDFty is one library crate, `pdfty`, and a command-line tool, `pdfty-cli`. Inside the library the code is split into layers, each a private module under `src/internal/`; each layer uses only the layers below it.

```text
crate root   Document, and the public modules that re-export each layer's stable parts
  │
  ├─ render   the rasterizer device                       (feature `render`)
  ├─ edit     builder, annotations, forms, fonts embedded (feature `edit`)
  │
  ├─ content  what a page draws                           (feature `content`)
  │    ├─ text     glyphs to words, lines and blocks; search; selection
  │    ├─ interp   the content stream interpreter and the Device trait
  │    ├─ ops      content stream operators: one type, a parser and a writer
  │    ├─ font     font programs, encodings, CMaps, glyph outlines, ToUnicode
  │    ├─ image    image filters and codecs, samples, color conversion
  │    ├─ color    color spaces and blending
  │    └─ shading  axial, radial and mesh shadings
  │
  └─ core     the file
       ├─ model    typed dictionaries: pages, outline, links, labels, metadata
       ├─ write    incremental saves and full rewrites, compression, encryption
       ├─ store    loaded, changed and new objects
       ├─ crypt    security handlers: RC4, AES-128, AES-256
       ├─ filter   the filters the file structure needs
       └─ syntax   lexer, objects, xref, object streams, repair, data source
```

## One crate, one public surface

The public API is what the crate root and its modules re-export, item by item. The layers are private, so an item the root does not re-export can change in any release, and no user can come to depend on it. Tests, examples and fuzz targets go through the public API too, so a test that breaks on a refactor has found a break users would see. Every type in the signature of a re-exported trait is re-exported as well, and `crates/pdfty/tests/device.rs` implements `Device` from outside the crate, so a missing re-export fails the build.

Features carry the heavy parts: `content`, `standard-fonts` (about 290 KB of font data), `codecs`, `cjk-cmaps`, `render` and `edit`. Glyph outlines stay unconditional within `content`: the font parser is small, pure Rust, and needed by every build that draws. The crate needs Rust 1.92; CI tests on 1.92 with default and with all features.

**Rejected: a crate per layer.** The layers began as separate crates behind a facade that re-exported them. Every published crate is a public API to keep stable, so each boundary would have become a semver promise, every type crossing it public, and every release five crates in lockstep. Features give users the same choice of what to build.

**Revisit when** someone needs one layer alone, without the rest, and its boundary has held through two phases. Splitting a crate out later breaks no one, since its items stay re-exported from `pdfty`; merging published crates back would break everyone who named them.

Two things in the repository are never published: `pdfty-bench`, which holds the comparison harness with its corpus scripts, text ground truth and results; and `fuzz/`.

## Signatures as a feature of their own

Planned for [Phase 7](../PLAN.md#phases). Verifying a signature is a read: a viewer wants it without the builder, the forms or redaction. It also brings the heaviest and most security-sensitive dependencies (CMS, X.509, RSA, ECDSA, and an HTTP client for timestamps behind a feature of its own). So `sign` will need only the file layer, which gives it the byte ranges to hash and the incremental save to sign into. A visible signature needs an appearance stream, which only `edit` can build, so it needs both features.

The file layer decrypts and encrypts through a security handler trait and ships only the standard (password) handler. The public-key handler needs CMS too, so it comes with `sign` and is passed to the store when a document is opened or saved.

## The data source

Every read of a file goes through the `DataSource` trait, which has two methods: the file's size, and the bytes at an offset and length. It is implemented for `Bytes`, which a whole file in memory slices for free, and for `FileSource`, which reads a file in blocks of 64 KiB and keeps the last 32 blocks. A program that fetches a file by HTTP range implements the trait over the ranges it has. `CountingSource` wraps any source and counts the bytes it hands out, which is how the byte budget for a linearized file's first page is measured.

**Rejected: reading the whole file first.** Reading the whole file into memory and parsing every object before a caller sees one is simple, and it makes "open a 1,000-page file and show the first page" cost the whole file, in time, in memory, and over a network. PDFty reads only what is asked for, so the reader starts from offsets, not from a buffer it owns.

**Rejected for now: a memory map.** A memory map gives the operating system's page cache for free, but it needs `unsafe`, and a file truncated or rewritten while it is mapped ends the process with `SIGBUS` instead of returning an error.

**Revisit when** a benchmark shows block reads are a measurable share of opening or drawing time, or a caller needs a source the two methods cannot express, such as one that reads asynchronously.

## Objects own their data

`Object` is an enum of the PDF types. A `Dictionary` is an ordered map of `Name` to `Object`, kept in the file's order so a rewrite looks like its source; a `Name` holds its decoded bytes; and the bytes of strings and streams are `Bytes`, shared slices of the source that cost a reference count to clone, not a copy. A stream keeps its data as stored, before any filter, so a full rewrite copies image data without decoding it.

**Rejected: borrowing from the file.** Objects that borrow from the file's buffer avoid even the reference count. But the lifetime reaches every type and function above the parser, a loaded object cannot live in the same map as an edited one that owns new bytes, and a file read in blocks has no single buffer to borrow from.

**Rejected: copying every byte.** Owning a `Vec<u8>` for every string and stream copies every image and content stream once when loaded and again when cloned for an edit.

**Revisit when** profiles show reference counting or dictionary lookups as a real cost, or a typed layer needs a representation the untyped one cannot round-trip.

## One object store for reading and writing

One `Store` answers every request for an object. It looks in the changed objects first, then the objects already loaded, then parses the object from the source through the cross-reference table, decrypting it if the file is encrypted. An edit puts a new version in the changes, so the next reader, the interpreter included, sees it at once. A save writes only the changes as an incremental update, or every reachable object for a full rewrite. The store also caches what readers derive from objects, such as parsed fonts, keyed by object and type, and drops them all on any edit, since a derived value can depend on objects other than its key. Fonts and decoded images, the largest of these, each stay within a byte budget. An image is kept as shrunk for the size it shows at, so a page drawn a tile at a time decodes and shrinks it once; a page still pays for it against its own limit, so what a page may draw does not depend on what was drawn before.

**Rejected: a read model and a write model.** With reading and writing apart, an edit has to be copied into the read side before it can be drawn, and a reader written against a read-only model breaks the first time it meets an edited object.

**Rejected: loading every object at open.** That makes every lookup a map hit and makes opening cost the whole file. Lazy loading through the cross-reference table lets the first page of a linearized file load from a few percent of its bytes.

**Revisit when** two threads need to edit one document at once, which the store's locks do not provide, or a save needs to write objects in an order the change map cannot give.

## Typed dictionaries over untyped objects

Untyped dictionaries are the ground truth, so nothing a file holds is lost. The parts programs work with, such as outlines and annotations, are read through typed Rust structs, declared with a `macro_rules!` macro that lists each dictionary's keys. A typed edit keeps the keys the struct does not know. A key with the wrong type is a warning and the default value, not an error.

**Rejected: a derive macro.** It would need a crate of its own and add `syn` to every build, even one that only wants the parser.

**Revisit when** the declarative macro cannot express what a dictionary needs.

## Lenient or strict reading

In lenient mode, the default, reading never fails a whole page for one bad object: it records a warning and goes on. In strict mode the same event is an error. Writing and editing return typed errors in both modes. Signature verification, redaction and validation will always report every repair made to the file, because a silent repair there can hide what a signature covers or leave content behind.

If the cross-reference table was rebuilt, an incremental update would point back at the broken table, so such a file is saved as a full rewrite, with a warning. If it also holds signatures, which a full rewrite invalidates, the save returns an error unless the caller asks for the rewrite.

## Where a filter chain is split

The file layer owns the filters that the file's own structure needs (Flate with predictors, LZW, ASCIIHex, ASCII85, RunLength) and never depends on an image codec. For a stream whose chain ends in an image filter, such as ASCII85 then DCT, it decodes up to that filter and returns the remaining bytes with the name and parameters of the filter still to run. The content layer finishes the job. A full rewrite therefore copies image data without decoding it.

## Limits

One `Limits` value, set when a file is opened and kept by the store, caps everything a file controls: nesting depth, the decoded size of one stream and of one page, the operators run per page, the depth of form XObjects, the pixels of an image and of a page, function samples, shading triangles, the bytes kept for decoded images, shadings, masks and layers, the objects and object-stream bytes cached, the length of xref chains, and the warnings kept. It carries a cancel flag that the interpreter and the decoders check. The defaults are safe for untrusted input, and the hostile test set has a file for each cap. Constants that only shape a correct drawing, such as the widest tile, stay constants in the code that uses them.

**Rejected: constants in each module.** A caller could neither see nor change them: a server drawing untrusted files could not lower them, and a tool drawing posters could not raise them. One value makes the attack surface one type to read.

**Rejected: relying on the caller's timeout.** A timeout does not stop memory growth, and killing a thread mid-call leaves nothing to report. Caps that fail early with a typed error, and a cancel flag checked inside the long loops, let the caller stop a file without losing the process.

Every walk over a graph (the page tree, resources, outlines, form XObjects) also detects cycles, and PDFty never starts a thread of its own.

**Revisit when** a new decoder or walk over a graph is added: it gets a cap here and a file in the hostile set in the same change.

## The device trait

The interpreter walks a content stream and calls a `Device`: fill or stroke a path, show a glyph, draw an image, fill a shading, push and pop clips, groups, masks and tiles. The rasterizer and text extraction are each a device, so both read a page the same way. A device says what it needs through flags (`supports_glyphs`, `supports_outlines`, `supports_images`, `supports_shadings`, `supports_masks`), and the interpreter skips the work a device does not need, so text extraction never decodes an image or loads a glyph outline. A device that asks for glyphs receives each one with its font, code, Unicode, origin, advance and box.

**Rejected: a display list.** Recording a page into a list of drawing commands suits a viewer that redraws a page many times, but makes every consumer pay for everything on the page: text extraction would decode every image to put it in the list. A display list can still be built later as a device that records.

**Rejected: one interpreter for each consumer.** A separate, simpler walk for text extraction always drifts from the drawing walk: text inside a form XObject, a Type 3 glyph or a clipped group is found by one and missed by the other.

**Revisit when** a device needs something the callbacks do not carry. The trait is public API, so that change waits for a major release.

## One operator type, read and written

`ops` holds the content stream operators with a parser and a serializer. The interpreter reads them; appearance streams, flattened forms and the document builder write them. Redaction will parse a stream, drop what lies under the area, and write the rest back. Nothing else builds content streams by hand.

## The rasterizer

Pages are drawn with `vello_cpu`, behind the device boundary in the render layer. Everything specific to PDF (the interpreter, fonts, images, color, shading tables, grid fitting) is PDFty's own; `vello_cpu` fills paths, clips, composites layers and samples images. The repository's lockfile holds it at one version, so the pixel comparison in `pdfty-bench` measures changes in PDFty's code, not in the rasterizer.

**Rejected: writing a rasterizer first.** A rasterizer of our own is a large project, and writing it before anything could draw would have delayed the pixel comparison, the test bed for every later feature.

**Rejected: another 2D library.** Others would draw as well; `vello_cpu` is the one the comparison was calibrated against.

**Revisit when** the comparison's mismatch tags show failures that come from `vello_cpu`, or drawing speed misses its target because of it.

## Matching the reference

The pixel comparison is mainly against MuPDF, and a few rules are set the way MuPDF sets them, even where the specification allows otherwise or a cleaner drawing would look better: glyph origins on a subpixel grid, tile offsets cut to whole pixels, hairlines a fifth of a pixel wide. Each such rule is a named constant or a commented branch that says what MuPDF does, so none is matched by accident.

**Revisit when** the API is reviewed for 1.0: the rules are gathered in one list then, so a viewer can ask for the cleaner drawing.

## Fonts that are not embedded

Many files name a font and do not carry it. PDFty never looks for system fonts, whose names and versions differ on every machine.

- **The standard 14 fonts.** Their widths are always built in. The `standard-fonts` feature adds outlines from metric-compatible open fonts, and the Latin glyphs of CJK fonts.
- **Other missing fonts.** The caller can pass a `FontSource` that takes the font's name and flags and returns font data. Without one, PDFty falls back to the nearest standard font.
- **Predefined CMaps.** CJK files rely on Adobe's CMap resources. The `cjk-cmaps` feature bundles them, so a program that does not need CJK can leave them out.

## Build or depend

Everything specific to PDF is written here. General-purpose building blocks are depended on first, each behind an interface of ours, and replaced only when a measured need shows up. Every dependency is checked for its license, its `unsafe`, and whether it builds for WebAssembly before it is added.

| Building block | Choice |
|---|---|
| Flate | `miniz_oxide` |
| JPEG | `zune-jpeg` and `jpeg-decoder`; see [The JPEG decoders](#the-jpeg-decoders) |
| JPEG 2000, JBIG2, CCITT | ours, written from the standards (T.800, T.88, T.4 and T.6) |
| Predefined CMaps | Adobe's files, packed into `cmaps/`; the reader is ours |
| Font parsing | `skrifa` for the tables; encodings, CID mapping and substitution are ours |
| Text shaping | `harfrust`, which reads fonts with the same `read-fonts` as `skrifa` |
| Font subsetting | `subsetter`; our own only if it cannot keep the tables we need |
| Rasterizer | `vello_cpu`; see [The rasterizer](#the-rasterizer) |
| ICC color | ours, a small reader; see [Color profiles](#color-profiles) |
| Cryptography | RustCrypto crates; we never write our own |
| Signature containers | RustCrypto's `cms`, `x509-cert` and `der`; chain building and the PDF parts ours |

hayro, lopdf, pdf and pdf_oxide are studied for behavior and for the broken files they had to handle, and their code is never copied. Where their licenses allow, their test files are a source of cases.

## Color profiles

A color is converted by the profile the file gives for it: an ICCBased space by its own, and DeviceCMYK by the page's `/DefaultCMYK` or the press profile of the document's output intent. Without one, DeviceCMYK converts by a bundled profile of a common press (US web offset on coated paper, SWOP), as Acrobat, PDFium and Poppler show it: full magenta is (236, 0, 140), and black ink alone a very dark gray, (35, 31, 32). A press's inks are far from the plain arithmetic of 1 minus the ink, which is off by 30 levels of 255 on average. DeviceGray and DeviceRGB are taken as sRGB. A profile that is sRGB in all but rounding is dropped when read, so the most common one costs nothing.

The reader is ours (`content/icc.rs`): matrix, gray and table profiles of versions 2 and 4, to sRGB only. On the 74 gray, RGB and CMYK profiles found in the Common Crawl corpus it gives the same color as LittleCMS to within one level of 255.

The bundled profile is 8 KB and in the public domain. It gives the same color as Adobe's own SWOP profile to within one level on average.

**Rejected: a formula fitted to the profile.** Sixteen ink mixtures and a curve for each ink are off by 5 levels on average and by up to 60.

A page that overprints is drawn once for its black ink and once for the others, and the two are added. A page that only blends in CMYK blends in RGB: judged against Poppler, that came as close or closer, in one pass.

A spot ink given in RGB or Lab keeps that color; one given in CMYK is mixed with the page's other inks before the press conversion.

**Rejected: a color management crate.** Only one direction to one space is needed, which is a few hundred lines, and the C libraries would break the build for WebAssembly.

**The comparison judges it only in part.** The MuPDF build it uses ignores profiles, and PDFium ignores output intents and scales black in its own way, so pages that differ for that reason are accepted by name. Of the 49 pages that changed when profiles were first applied, 42 came closer to Poppler and 40 to PDFium.

**Revisit when** a file is found that depends on another rendering intent, or drawing for a display that is not sRGB is asked for.

## The JPEG decoders

Two decoders are in use: `zune-jpeg` decodes at full size, and `jpeg-decoder` decodes at a reduced DCT scale (a half, a quarter or an eighth), which `zune-jpeg` cannot do. A large photograph drawn small is decoded at the reduced scale, which is faster and gives the pixels viewers commonly show. Both decoders hold `unsafe`, so both run under the `image` fuzz target with AddressSanitizer.

**Rejected: one decoder.** `jpeg-decoder` alone is slower at full size, where most images are drawn; `zune-jpeg` alone would decode a photograph drawn small at full size and then shrink it.

**Rejected for now: our own decoder.** A baseline and progressive decoder with DCT scaling is a few thousand lines, and its edge cases (broken markers, CMYK and YCCK, Adobe transforms) are where the existing decoders have spent years.

**Revisit when** a fuzz run finds a memory error in either decoder, or a drawing difference traced to one of them cannot be fixed upstream.
