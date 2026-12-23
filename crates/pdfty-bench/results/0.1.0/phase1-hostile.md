# Comparison: phase1-hostile

40 files, of which MuPDF finds pages in 27 and 0 encrypted. Agreement is with MuPDF, on those files; "Pages where MuPDF finds none" counts the others a crate recovers pages from.

Each task runs 5 time(s) per crate, file and page after 1 warm-up run(s), in a child process capped at 1024 MiB and 30 s; times are medians and peaks the largest. A crash is a panic, an abort or the memory cap. Judges: MuPDF 1.23.10, qpdf 12.4.3, pypdfium2 5.15.2, PDFium 159.0.8149.0.

qpdf opens 29 of the files without a password, 8 of them with nothing to warn about.

Accepted differences: no list was found, so every difference counts.
## Decrypt

Nothing to judge: no file here that MuPDF opens, and none encrypted.

## Incremental save

One object changed and saved as an incremental update, over 27 files.

| Crate | Written | Original bytes kept as a prefix | Valid in qpdf | Page count agrees | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|---|
| pdfty | 27 | 15 / 27 | 18 / 27 | 27 / 27 | 0 | 0 | 0 | 0.6 | 43.4 | 7.5 |
| lopdf 0.48 | 26 | 26 / 27 | 6 / 27 | 17 / 27 | 1 | 0 | 0 | 3.0 | 55.8 | 8.9 |
| pdf 0.10 | 14 | 14 / 27 | 0 / 27 | 14 / 27 | 13 | 0 | 0 | 0.6 | 62.0 | 7.7 |

## Merge

Every page of the partner file appended and the whole written anew, over 27 files.

| Crate | Written | Page count is the sum | Valid in qpdf | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|
| pdfty | 27 | 26 / 27 | 19 / 27 | 0 | 0 | 0 | 0.7 | 42.3 | 7.6 |
| pdf_oxide 0.3 | 26 | 26 / 27 | 14 / 27 | 1 | 0 | 0 | 2.1 | 56.5 | 9.5 |

## Open

Agreement is with MuPDF over 27 files, and with qpdf over the 15 it opens.

| Crate | Opened | Page count agrees | Page count agrees with qpdf | First page size agrees | Pages where MuPDF finds none | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|---|---|
| pdfty | 27 | 26 / 27 | 13 / 15 | 25 / 27 | 0 | 0 | 0 | 0 | 0.3 | 41.3 | 7.4 |
| lopdf 0.48 | 26 | 25 / 27 | 13 / 15 | 24 / 27 | 0 | 1 | 0 | 0 | 2.9 | 56.6 | 8.6 |
| pdf 0.10 | 13 | 13 / 27 | 13 / 15 | 12 / 27 | 0 | 14 | 0 | 0 | 0.3 | 79.9 | 7.6 |
| pdf_oxide 0.3 | 26 | 26 / 27 | 14 / 15 | 24 / 27 | 0 | 1 | 0 | 0 | 1.0 | 57.6 | 8.5 |

## Draw

The first, middle and last page of each file at 150 dpi, opening the file included, over the 69 pages a reference drew. A page matches a reference when at most 1% of its pixels differ by more than 64 of 255 in a channel, and passes when it matches either.

| Crate | Drawn | Pass | Match MuPDF | Match PDFium | Accepted differences | Fail where a reference draws | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| pdfty | 69 | 65 / 69 | 65 / 69 | 6 / 69 | 0 | 4 | 0 | 0 | 0 | 14.7 | 51.4 | 23.4 |
| hayro 0.10 | 64 | 10 / 69 | 9 / 69 | 5 / 69 | 0 | 59 | 5 | 0 | 0 | 12.8 | 29.3 | 24.7 |
| pdf_oxide 0.3 | 63 | 9 / 69 | 9 / 69 | 4 / 69 | 0 | 60 | 5 | 1 | 0 | 39.2 | 44.2 | 29.4 |

## Full rewrite

Over 27 files.

| Crate | Rewritten | Valid in qpdf | Page count agrees | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|
| pdfty | 27 | 22 / 27 | 26 / 27 | 0 | 0 | 0 | 0.4 | 45.1 | 7.5 |
| lopdf 0.48 | 26 | 15 / 27 | 26 / 27 | 1 | 0 | 0 | 2.9 | 50.6 | 8.8 |
| pdf 0.10 | 13 | 0 / 27 | 13 / 27 | 14 | 0 | 0 | 0.5 | 88.7 | 7.6 |
| pdf_oxide 0.3 | 26 | 20 / 27 | 26 / 27 | 1 | 0 | 0 | 1.2 | 56.4 | 9.4 |

## Split

The middle page of each file written as a document of its own, over 27 files.

| Crate | Written | One page, its size agrees | Valid in qpdf | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|
| pdfty | 27 | 24 / 27 | 22 / 27 | 0 | 0 | 0 | 0.5 | 43.8 | 7.5 |
| lopdf 0.48 | 26 | 23 / 27 | 15 / 27 | 1 | 0 | 0 | 3.1 | 53.4 | 8.8 |
| pdf_oxide 0.3 | 26 | 23 / 27 | 20 / 27 | 1 | 0 | 0 | 1.3 | 58.3 | 9.5 |

## Failing pages by feature

Pages that pass no reference, by what the page uses; a page with several features counts under each.

| Feature | Pages with it | hayro 0.10 fails | pdf_oxide 0.3 fails | pdfty fails |
|---|---|---|---|---|
| annotations | 0 | 0 | 0 | 0 |
| CID fonts | 0 | 0 | 0 | 0 |
| JPEG 2000 | 0 | 0 | 0 | 0 |
| patterns | 0 | 0 | 0 | 0 |
| shadings | 0 | 0 | 0 | 0 |
| spot inks | 0 | 0 | 0 | 0 |
| transparency | 1 | 0 | 1 | 1 |
| Type 3 fonts | 0 | 0 | 0 | 0 |
