# PDFty plan

What is finished, what comes next, and when each phase counts as done. The [roadmap](ROADMAP.md) has the goals and what is out of scope, the [design](docs/design.md) how PDFty is built and why, and [testing](docs/testing.md) how each part is proven correct.

## Status

As of 2026-12-23, at about 46,000 lines of Rust, measured against the "done when" lines under [Phases](#phases) with the numbers in `crates/pdfty-bench/results/0.1.0/`. This section is rewritten at the end of every phase.

| Part | State | Evidence, and what is open |
|---|---|---|
| Phase 1, reading and writing | Built; proof nearly complete | Performance set: 52 of 52 open, rewrite, merge and split with the page count agreed and valid in qpdf; incremental save keeps the prefix on 50 of 52. Hostile set: 27 of 27 open with no crash or timeout, page count agrees on 26. Open: the 24-hour fuzz run (below). Both crates pass `cargo publish --dry-run`; their names are not reserved. |
| Phase 2, thin path to pixels | Done by its numbers | 2137 of 2313 pages of the hayro suite pass (92.4%), against 1659 for hayro; the comparison is a CI workflow. |
| Phase 3, text and structure | Built; not yet proven | The `Device` trait takes glyphs one by one with their codes and Unicode; the typed dictionary macro reads outlines, links, destinations, page labels, metadata and embedded files; text extraction with reading order, hyphenation and right-to-left; search with a box per matched character; selection by point, word and line. Open: the text truth has 240 drafted pages and none hand-checked, so word accuracy is not yet scored against pdf_oxide and pdftotext. |
| Phases 4 and 5, drawing | 97.1% match, the rest accepted with a note; timings to be measured again | Common Crawl on 2026-12-23, first, middle and last page of 996 files: 2167 of 2232 pages pass MuPDF or PDFium (97.1%), with no error, crash or timeout. The other 65 are accepted in `crates/pdfty-bench/accepted-differences.txt`: 20 are font-design differences, 10 are drawn by the file's own press profile, and 35 hold CMYK without a profile, which PDFty draws in press colors as PDFium does and MuPDF as built here does not, while their shapes follow MuPDF. All 35 passed (98.7% in all) before that change, and all came closer to Poppler with it. That run was split in parts and is not saved; the saved one is of 2026-12-19 (2181 pages, median 27.7 ms, p95 141.4 ms). Speed meets its target: 0.25 times pdf.js's time against at most 1.5, and 1.94 times PDFium's against at most 3 (`phase5-speed.md`). |
| Phase 6, creating content | Built; not yet proven | The `edit` feature embeds TrueType and CFF fonts as Type0 fonts subset to the glyphs used, with widths and a ToUnicode CMap, and shapes text with `harfrust`, writing `/ActualText` where glyphs are reordered. `DocumentBuilder` makes documents page by page; thirteen common annotation kinds are added, edited and removed with appearance streams; metadata is written to both the info dictionary and XMP; embedded files are added and removed; form fields are read, filled with appearance streams, and flattened. Open: the checks in other readers and veraPDF, and the comparison with lopdf, krilla, printpdf and pdf_oxide. |
| Fuzzing | Nine targets; no 24-hour run yet | The longest runs were stopped early: by their logs, six targets ran clean for about 13.5 hours, and `font` and `image` for about 3 hours since their fixes. `font` hit an exponential parse in `read-fonts`' Type 1 parser and `image` a JBIG2 text region that copies symbols without end; both are now guarded, with their inputs as seeds. All of it predates `skrifa` 0.50. The newest target, `edit`, fills forms, changes annotations and saves; short runs of all nine targets on 2026-12-24 found one crash, on an image without pixels, now fixed. |
| Harness | Every operation, two references | Open, draw, full and incremental save, merge, split, decrypt and text; MuPDF and PDFium as references with qpdf for structure; the first, middle and last page; feature tags on failing pages; a second score with MuPDF's fonts; results per version; the long-run gate. |
| CI | Complete for now; started by hand | Format, clippy, tests, each feature alone, `cargo doc`, `cargo-deny`, the MSRV, wasm, a short and a long fuzz run, and the comparison. |

## Next steps

1. Publish the repository as `pdfty`, with private vulnerability reporting on, then reserve `pdfty` and `pdfty-cli` on crates.io. The registry held neither on 2026-12-23.
2. Fuzz all nine targets for a full 24 hours on the current code.
3. Report the Type 1 parse to `read-fonts` upstream (fontations): procedures nested right after integers take its parser exponential time. Our guard is `crates/pdfty/src/internal/content/font/type1_guard.rs`, and the input is `fuzz/seeds/font/type1-nested-procedures`.
4. Run the Common Crawl drawing comparison again with nothing else running, so the timings are fair, and bring the Status table up to date:

    ```bash
    cargo pdfty-bench compare crates/pdfty-bench/corpora/commoncrawl --rival pdfty --task render --runs 1 --warmup 0 --out crates/pdfty-bench/results/0.1.0 --label phase5-commoncrawl
    ```

5. Hand-check at least 200 of the 240 drafted text truth pages, then score text extraction against pdf_oxide and pdftotext to close Phase 3.
6. Prove Phase 6: open built documents and annotations in the other readers, filled forms in Acrobat Reader and Firefox, and run its comparison. Forms filled from the corpora, 46 pages, already show the same values in MuPDF, PDFium (Chrome) and Poppler (Okular).
7. Decide how the Japan1 backslash, CID 61, is treated: it is a yen sign in that collection.
8. Move a real program's saving to `pdfty` behind a flag; its bug reports are the Phase 1 API review.

## Known gaps

Two drawing gaps are known and affect no corpus page: a non-isolated group with a blend mode of its own is drawn as isolated, since doing it exactly needs the group's own alpha drawn separately; and knockout groups are drawn as ordinary ones, which already match MuPDF on the 11 corpus pages that use them.

ICC profiles are applied with the relative colorimetric intent and black point compensation whatever intent the file names. A page whose group blends in CMYK blends in RGB instead, and one that overprints takes its colors through RGB, so what blends there is close, not exact. CalRGB and CalGray are drawn as the device spaces, and a default color space (`/DefaultCMYK` and its kin) covers colors and images set directly, not the alternate space of a Separation.

Text that runs up, down or upside down on its page is laid out in its own direction, to the nearest quarter turn, and comes after the text that runs the way most of the page does. Text at other angles, as in a diagonal watermark, still breaks into short lines.

## Phases

Each phase ends with something usable. The numbers are starting targets, set again once a corpus run shows what is realistic. Every phase must also meet its targets in the [comparison with Rust crates](docs/testing.md#comparison-with-rust-crates).

1. **Reading and writing the file.** Built. **Done when:**
    - no corpus file causes a panic, a hang, or a breach of the limits, and fuzzing runs clean for 24 hours;
    - the page count agrees with qpdf and MuPDF on 99.5% of the files both of them open;
    - every full rewrite passes `qpdf --check` and is drawn by MuPDF the same as the original;
    - an incremental save keeps the original bytes as a prefix;
    - loading every object the first page needs, from a real linearized 1,000-page file, reads under 5% of its bytes.
2. **A thin path to pixels.** Built. **Done when** 95% of the pages of a simple subset (no transparency, shadings or CID fonts) match the reference renderings, and the comparison harness runs in CI and on a developer's machine.
3. **Text and structure.** Built. **Done when** word accuracy and reading order on at least 200 hand-checked pages, fixed before the work starts, beat pdf_oxide's and pdftotext's.
4. **All fonts, images and color.** Built. **Done when** 98% of the corpus pages without transparency or shadings match the reference renderings.
5. **Full drawing.** Built. **Done when** 98% of all corpus pages match, every other page is fixed or accepted with a note, and drawing speed meets the target in the [roadmap](ROADMAP.md#goals).
6. **Creating content.** Built. **Done when:**
    - every edit is saved, reopened by PDFty, Poppler, MuPDF and PDFium, and drawn the same;
    - built documents pass veraPDF's syntax checks;
    - filled forms show the same in Acrobat Reader, Okular and browsers.
7. **Signatures, redaction, structure.** Not started.
    - Verify signatures against trust roots the caller supplies, and create PAdES signatures at levels B-B and B-T, visible or invisible, with a timestamp client behind a feature.
    - Read and write public-key encryption.
    - Redact by removing the text, image pixels and vector content under an area.
    - Read and write the structure tree for tagged PDF.

    **Done when** signatures verify in Acrobat Reader and pass an external validator, and no other tool can extract redacted text.
8. **1.0.** Not started. An API review and freeze, a review of the MuPDF rules PDFty imitates, and documentation and examples for each feature. A PDF viewer built on hayro and lopdf can move to PDFty here, or earlier per feature: saving after Phase 1, reading and drawing after Phase 5.

## Risks

- **The long tail of broken files.** Most of the work after the first year is files that do something odd. The corpus and the reference comparison keep this tractable.
- **Borrowed parts.** The JPEG decoders, the rasterizer and the font parser come from other projects. Each sits behind an interface of ours, so one that goes unmaintained or blocks a fix can be forked or replaced without touching the layers above.
- **Unsafe code in dependencies.** `zune-jpeg` and `jpeg-decoder` hold `unsafe`, in a project that forbids it at home. Every fuzz target runs under AddressSanitizer, and we write our own decoder if one of them blocks a fix or fails a fuzz run.
- **Signatures and redaction carry legal weight.** They need external validation before being called done, and are marked experimental until then.
- **Bug-compatibility.** Comparing pixels with one renderer rewards imitating its quirks. A second reference, and the [rule for imitating MuPDF](docs/design.md#matching-the-reference), keep that in sight.
