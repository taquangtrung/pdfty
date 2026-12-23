# PDFty roadmap

Where PDFty stands and where it is going. The order below is the plan; there are no dates. The [design](docs/design.md) explains how PDFty is built, and the [user guide](docs/guide.md) how to use what exists today.

## Goals

- **One library, one object model.** Parsing, drawing, extraction and writing share one document, so an edit is drawn without saving and reloading, and no second library is needed.
- **Correct on real files.** Real PDFs are broken in thousands of small ways. Every reader path repairs what it can and never panics on input.
- **Safe on hostile files.** No input makes PDFty panic, hang, or use memory without bound. Every read runs under limits the caller can set.
- **Lossless editing.** A save keeps every object it did not change, byte for byte, so signatures stay valid and nothing PDFty did not understand is lost.
- **Pure Rust.** No C or C++ dependencies, so it builds anywhere Rust does, WebAssembly included.
- **Fast enough to be the default.** Opening a 1,000-page file and drawing its first page reads under 5% of the file's bytes. Drawing the benchmark set takes at most 1.5 times as long as pdf.js and 3 times as long as PDFium.

## Done

- **Reading and writing the file.** Cross-reference tables and streams, object streams, repair of broken files, lazy loading through a data source, linearized first-page loading, decryption (RC4, AES-128, AES-256) and encryption (AES-128, AES-256), incremental saves and full rewrites, and page edits: add, remove, reorder, rotate, crop, merge and split.
- **Text and structure.** Text extraction with reading order, hyphenation and right-to-left text, search with match boxes, and the outline, links, named destinations, page labels, metadata, embedded files and portfolios.
- **Drawing.** Every PDF font type, every image filter, Lab, Indexed, Separation and DeviceN color, strokes, all seven shading types, patterns, transparency groups, soft masks, blend modes and optional content.
- **Creating content.** TrueType and OpenType fonts embedded and subset to the glyphs used, text shaping, a builder for new documents (text, images, vector graphics, links, outlines), annotations created and edited with generated appearance streams, AcroForm filling and flattening, embedded files added and removed, and XMP metadata written.
- **The command-line tool,** which inspects, checks, rewrites, decrypts, encrypts, merges and splits files.

## Next

1. **Hardening drawing:** the remaining differences on real-world pages, mostly transparency in CMYK, CID fonts, CCITT images and annotation appearances; and applying ICC profiles, whose colors are now drawn as plain gray, RGB or CMYK.
2. **Proving text extraction:** scoring word accuracy and reading order against a hand-checked set of real pages.
3. **Proving created content:** checking that built documents, annotations and filled forms look the same in other readers.
4. **Signatures, redaction and structure:** verifying signatures and creating PAdES signatures, visible or invisible; certificate (public-key) encryption; redaction that removes the content under an area instead of covering it; and the structure tree for tagged PDF.
5. **1.0:** an API review and freeze, with documentation and examples for every feature.

After 1.0: an SVG output device, long-term signature validation (PAdES B-LT and B-LTA), PDF/A and PDF/UA validation and conversion, linearized writing, OCR as a crate of its own, and a WebAssembly build with a JavaScript API.

## Not planned

- Running JavaScript in PDFs. Scripts are read and kept, never run.
- XFA forms beyond reading their data; they are deprecated in PDF 2.0.
- 3D content and multimedia beyond keeping them intact.
- A GUI. PDFty is a library for programs that build one.
- Finding system fonts. A program supplies fallback fonts through a callback; PDFty ships only built-in substitutes for the standard 14 fonts and for the Latin glyphs of CJK fonts.

## How correctness is checked

In short; [testing](docs/testing.md) has the details.

- **Fuzzing.** Every parser and decoder is fuzzed, under AddressSanitizer, in CI and in long runs before a release.
- **Hostile files.** A test file exists for every limit, and none may cause a crash, a hang or unbounded memory use.
- **Rendered pages.** Pages from thousands of real-world files are drawn and compared, pixel by pixel, with established renderers; every page that differs is either fixed or accepted with a written reason.
- **Round trips.** Files are saved and reopened, and saved files are checked by independent tools.
