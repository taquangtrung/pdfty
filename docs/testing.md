# Testing PDFty

How PDFty is checked against real files, other renderers and other Rust crates. Correctness on real files is the whole game, so testing is built before features. The phases named here are those of the [plan](../PLAN.md#phases), which also holds the latest results.

## Kinds of tests

- **Corpora.** The pdf.js test corpus, PDFium's test files, the Isartor and veraPDF corpora for PDF/A, GovDocs1 samples for real-world variety, and a folder of files that broke something, each added with its fix. Large corpora stay outside the repository, fetched by a script that pins each file by hash. Each corpus's license is recorded, and only files that may be redistributed are committed.
- **Structural checks.** From Phase 1, before anything can be drawn, PDFty is compared with qpdf and MuPDF on what they report for each file: whether it opens, the page count, page sizes, and whether a rewritten file is still valid.
- **Reference renderers.** Each page is drawn by PDFty, by MuPDF and by PDFium, and compared by a fixed rule: a page matches when at most 1% of its pixels differ by more than 64 of 255 in a channel, with a stricter tier of a tenth of a percent reported beside it so progress shows before pages pass. A page passes when it matches either reference, because matching one implementation alone rewards its bugs; a page that matches neither is a real difference. Every file is compared on its first, middle and last page, not only the first.

    The harness tags each failing page with the features the interpreter saw on it (transparency, shadings, Type 3, CID fonts, JPEG 2000, patterns, spot inks, annotations), and the counts of those tags decide the order of the drawing work. Differences that stay are listed in a file of accepted differences with a reason per file, never skipped in the harness's code. The reference images are made once per renderer version and cached, so the comparison runs on a developer's machine without the renderers installed.
- **Text ground truth.** A fixed set of hand-checked pages with the expected words and reading order, covering columns, tables, right-to-left and CJK text. It is built at the start of Phase 3 and not changed to suit the results.
- **Round trips.** Every writing feature is tested by saving, reopening in PDFty and two other readers, and comparing what each draws and extracts.
- **Fuzzing.** `cargo fuzz` targets, each under AddressSanitizer so that `unsafe` code in a dependency is checked as well:
    - `open` and `rewrite`: the parser, repair and the writer's round trip.
    - `filters`: every filter and predictor under hostile `/DecodeParms`.
    - `ops`: the operator parser and the serializer's round trip.
    - `draw` and `rasterize`: the interpreter, and the pixels it makes, over a page whose content stream, fonts and resources are the input.
    - `font`: every font kind's program, CMap and encoding.
    - `image`: each codec's samples (DCT, JPEG 2000, JBIG2, CCITT).

    Seeds for every target are committed, and an input that crashed or hung a target joins them once it is fixed. The seeds that follow the layout of the page built from the input are written by `cargo run --example write_seeds` in `fuzz/`, and a test fails when they fall behind it. CI, started by hand, runs each for a few minutes, and the long run for hours; nothing in the content layer is called done before its target has run clean for a night. Every target runs under a memory cap and a time limit per input, so a hang or a blowup is a failure just as a panic is.
- **Limits.** Hand-made hostile files (decompression bombs, cyclic page trees, deep nesting, huge image sizes, a stream that fails on every operator, thousands of small images on one page) each have a test that the limit stops them, and the hostile set of the comparison holds them all.
- **Benchmarks.** Opening, drawing, and extracting a fixed set of files, with pdf.js and PDFium timed on the same set and machine, tracked over time so a slowdown is seen when it lands.
- **Rust crates.** Each phase is compared with the Rust crates it replaces, as set out [below](#comparison-with-rust-crates).

## Comparison with Rust crates

PDFty claims to replace the Rust PDF crates people use today, so every phase measures it against them on the same files and the same machine. The rivals are competitors, not judges: correctness is still decided by qpdf, MuPDF, PDFium, veraPDF and the hand-checked text, and a rival only shows where PDFty stands among the choices a Rust program has.

| Crate | Version at setup | Compared in phases |
|---|---|---|
| `lopdf` | 0.48 | 1, 6 |
| `pdf` | 0.10 | 1, 3 |
| `pdf_oxide` | 0.3 | 1, 2, 3, 4, 5, 6, 7 |
| `hayro` | 0.10 | 2, 4, 5 |
| `pdf-extract` | 0.12 | 3 |
| `krilla` | 0.8 | 6 |
| `printpdf` | 0.13 | 6 |

The versions are pinned in `pdfty-bench` and raised on purpose, with the results before and after the bump kept side by side. A crate is added to the table when it becomes a common choice for a task in a phase, and dropped when it is no longer maintained.

### The harness

`pdfty-bench` holds one small adapter per crate behind a common trait with an operation for each task: open, page count, page sizes, decrypt, extract text, draw a page, full rewrite, incremental save, merge, split, fill a form, build a document from a spec, sign, verify, redact. An adapter implements only what its crate can do, and a missing operation is reported as "not supported", never as a failure. Each adapter is written from its crate's documentation and examples, using the crate's best API for the task, and reviewed so a slow or wrong call is ours to fix, not a loss for the rival.

Every run of one operation on one file happens in a child process under the same resident memory cap (1 GiB) and time limit (30 seconds) for every crate, so a panic, an abort, a hang or a blowup in any crate is recorded as that crate's result and never stops the run.

The references run the same way: `qpdf` for structure (whether it opens, the page count, `--check` of a rewrite), MuPDF and PDFium (through `pypdfium2`) for drawing, and, for the speed targets in the [roadmap](../ROADMAP.md#goals), PDFium and pdf.js (through `pdfjs-dist` under Node). Every run records the versions of the tools.

### The file sets

All are fixed before the phase starts and never changed to suit the results; files are only added.

- **Real-world set:** the corpora under [Kinds of tests](#kinds-of-tests), for robustness and agreement.
- **Hostile set:** files damaged in known ways and the hand-made files of the limits tests, for robustness. Inputs that crashed a fuzz target are kept as its seeds instead, since most are not whole PDFs.
- **Performance set:** 50 files chosen to cover the cases that stress a library differently: short text documents, a 1,000-page linearized report, scanned pages with large images, CJK text, forms, a dense vector map, AES-256 encrypted files, files with broken cross-reference tables, and files over 100 MB.
- **Text set:** the hand-checked pages in [`crates/pdfty-bench/text-truth`](../crates/pdfty-bench/text-truth/README.md).
- **Creation specs:** 20 documents described in a neutral JSON format (pages, text runs with fonts, images, vector paths, links, outlines, form fields), which each crate that can create documents builds as closely as its API allows.
- **Signature set:** signed files with a known verdict: valid, tampered after signing, signed with an expired or untrusted certificate, changed by an incremental update after signing, and with several signatures.
- **External drawing sets:** the 1,672 test files of the hayro renderer (from pdf.js, PDFium, PDFBox and its own suite), and the first 1,000 files of Digital Corpora's CC-MAIN-2021-31 PDF corpus, gathered from the web. Neither is kept in git: `python3 -I crates/pdfty-bench/fetch_corpora.py hayro commoncrawl` downloads them into `crates/pdfty-bench/corpora/`.

### What is measured

Quality first, then speed and memory. Every timing is the median of five runs after one warm-up run, on one thread, with the file already in the page cache, in a release build of each crate with its default features plus those the task needs; the 95th percentile is reported beside the median. Peak memory is the child process's peak resident set size.

- **Phase 1, reading and writing:** the share of files each crate opens, out of the files qpdf opens; panics, hangs and memory blowups on the real-world and hostile sets; page count and page sizes agreeing with qpdf; encrypted files opened with the right password; full rewrites that pass `qpdf --check` and draw the same in MuPDF; incremental saves that keep the original bytes as a prefix; merges and splits whose page counts and content are right. Speed and memory: opening, counting pages, a full rewrite, an incremental save of one changed object, and the bytes read to load the first page of the 1,000-page file.
- **Phases 2, 4 and 5, drawing:** the share of pages that match the reference renderings within the perceptual threshold, on the subset each phase targets; pages a crate fails to draw at all. Speed and memory: time per page at 150 dpi, time to the first page of the 1,000-page file, and peak memory while drawing the performance set.
- **Phase 3, text:** word accuracy as the F1 score of the extracted words against the ground truth; reading order as the edit distance between the extracted word sequence and the expected one, normalized by length; correct Unicode on the CJK and right-to-left pages; search matches found and their boxes. Speed and memory: extraction time per page and peak memory.
- **Phase 6, creating and editing:** for each creation spec, whether the output passes veraPDF's syntax checks, opens in MuPDF, PDFium and poppler, draws the same in all three, and gives back the input text when extracted; the size of the output and of its embedded font subsets. For editing, forms filled and annotations added on real files, checked the same way. Speed and memory: time to build each spec, time to fill a form, peak memory.
- **Phase 7, signatures and redaction:** signature verdicts agreeing with the known verdict of each file in the signature set; signatures made by each crate accepted by Acrobat Reader and an external validator; for redaction, whether any rival, pdftotext or MuPDF can still extract text or image pixels from under a redacted area. Speed: time to verify and to sign.

### Targets

By the end of each phase, PDFty is at least as good as the best rival on every quality measure of that phase, has no panics or hangs where any rival has none, and its median time is at most 1.2 times the fastest rival's on every operation of that phase. A target missed at release is listed in the release notes with the reason and the issue that tracks it; it is never hidden by changing the file sets.

### Results

Each run writes a Markdown summary of the comparison tables and a `.summary` file that later runs are held against, both kept in the repository under `crates/pdfty-bench/results/` per PDFty version. It also writes a JSON file of every number per crate, file and operation, which stays on the machine that ran it. CI, started by hand, runs the Phase 1 comparison on the performance set, and the long run the full comparison; a drop of more than 5% in any measure against the last release fails the long run. Bugs found in a rival along the way are reported to that project.
