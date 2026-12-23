# Comparison: phase5-commoncrawl

996 files, of which MuPDF finds pages in 996 and 19 encrypted. Agreement is with MuPDF, on those files; "Pages where MuPDF finds none" counts the others a crate recovers pages from.

Each task runs 1 time(s) per crate, file and page after 0 warm-up run(s), in a child process capped at 1024 MiB and 30 s; times are medians and peaks the largest. A crash is a panic, an abort or the memory cap. Judges: MuPDF 1.23.10, qpdf 11.9.0, pypdfium2 5.15.2, PDFium 159.0.8149.0.

qpdf opens 996 of the files without a password, 686 of them with nothing to warn about.

Accepted differences: no list was found, so every difference counts.
## Draw

The first, middle and last page of each file at 150 dpi, opening the file included, over the 2232 pages a reference drew. A page matches a reference when at most 1% of its pixels differ by more than 64 of 255 in a channel, and passes when it matches either.

| Crate | Drawn | Pass | Match MuPDF | Match PDFium | Accepted differences | Fail where a reference draws | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| pdfty | 2232 | 2181 / 2232 | 2172 / 2232 | 1142 / 2232 | 0 | 51 | 0 | 0 | 0 | 27.7 | 141.4 | 25.4 |

## Failing pages by feature

Pages that pass no reference, by what the page uses; a page with several features counts under each.

| Feature | Pages with it | pdfty fails |
|---|---|---|
| substitute fonts | 838 | 31 |
| transparency | 1170 | 24 |
| CID fonts | 1059 | 18 |
| CCITT images | 113 | 9 |
| annotations | 420 | 7 |
| shadings | 100 | 3 |
| spot inks | 120 | 3 |
| JPEG 2000 | 32 | 2 |
| patterns | 45 | 2 |
| JBIG2 images | 17 | 1 |
| Lab color | 12 | 1 |
| Type 3 fonts | 16 | 0 |

## With MuPDF's fonts

MuPDF draws a font a file does not embed with URW's base 35 fonts, which pdfty cannot bundle under their AGPL license; it bundles PDFium's Foxit fonts instead. The 31 pdfty pages that fail with a substitute font were drawn again with URW's fonts from `/usr/share/fonts/opentype/urw-base35`, and 21 of them pass. pdfty passes 2202 / 2232 (98.7%) with them, against 2181 / 2232 (97.7%) with its own.
