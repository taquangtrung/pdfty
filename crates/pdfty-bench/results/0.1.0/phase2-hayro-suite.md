# Comparison: phase2-hayro-suite

1660 files, of which MuPDF finds pages in 1660 and 92 encrypted. Agreement is with MuPDF, on those files; "Pages where MuPDF finds none" counts the others a crate recovers pages from.

Each task runs 5 time(s) per crate, file and page after 1 warm-up run(s), in a child process capped at 1024 MiB and 30 s; times are medians and peaks the largest. A crash is a panic, an abort or the memory cap. Judges: MuPDF 1.23.10, pypdfium2 5.15.2, PDFium 159.0.8149.0.

qpdf is not installed: written files are not checked for structure.

Accepted differences: no list was found, so every difference counts.
## Draw

The first, middle and last page of each file at 150 dpi, opening the file included, over the 2313 pages a reference drew. A page matches a reference when at most 1% of its pixels differ by more than 64 of 255 in a channel, and passes when it matches either.

| Crate | Drawn | Pass | Match MuPDF | Match PDFium | Accepted differences | Fail where a reference draws | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| pdfty | 2307 | 2137 / 2313 | 2110 / 2313 | 1314 / 2313 | 0 | 176 | 6 | 0 | 0 | 15.2 | 144.1 | 24.5 |
| hayro 0.10 | 2306 | 1659 / 2313 | 1533 / 2313 | 1178 / 2313 | 0 | 654 | 3 | 3 | 1 | 14.9 | 110.9 | 25.9 |

## Failing pages by feature

Pages that pass no reference, by what the page uses; a page with several features counts under each.

| Feature | Pages with it | hayro 0.10 fails | pdfty fails |
|---|---|---|---|
| substitute fonts | 666 | 268 | 103 |
| CID fonts | 576 | 177 | 72 |
| transparency | 507 | 104 | 45 |
| patterns | 237 | 69 | 20 |
| annotations | 242 | 57 | 17 |
| spot inks | 190 | 52 | 23 |
| JPEG 2000 | 151 | 51 | 16 |
| shadings | 280 | 51 | 22 |
| CCITT images | 129 | 50 | 11 |
| Type 3 fonts | 93 | 32 | 23 |
| JBIG2 images | 86 | 26 | 6 |
| Lab color | 24 | 6 | 4 |
