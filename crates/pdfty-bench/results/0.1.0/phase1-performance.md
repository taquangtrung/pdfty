# Comparison: phase1-performance

52 files, of which MuPDF finds pages in 52 and 2 encrypted. Agreement is with MuPDF, on those files; "Pages where MuPDF finds none" counts the others a crate recovers pages from.

Each task runs 5 time(s) per crate, file and page after 1 warm-up run(s), in a child process capped at 1024 MiB and 30 s; times are medians and peaks the largest. A crash is a panic, an abort or the memory cap. Judges: MuPDF 1.23.10, qpdf 12.4.3, pypdfium2 5.15.2, PDFium 159.0.8149.0.

qpdf opens 52 of the files without a password, 42 of them with nothing to warn about.

Accepted differences: no list was found, so every difference counts.
## Decrypt

The 2 files MuPDF says are encrypted and opens with the password, each written back unencrypted.

| Crate | Written | Opens with no password | Page count agrees | Valid in qpdf | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|---|
| pdfty | 2 | 2 / 2 | 2 / 2 | 2 / 2 | 0 | 0 | 0 | 4.4 | 4.4 | 7.4 |
| lopdf 0.48 | 2 | 2 / 2 | 2 / 2 | 0 / 2 | 0 | 0 | 0 | 8.2 | 8.2 | 7.8 |
| pdf_oxide 0.3 | 1 | 1 / 2 | 1 / 2 | 1 / 2 | 1 | 0 | 0 | 6.6 | 6.6 | 8.8 |

## Incremental save

One object changed and saved as an incremental update, over 52 files.

| Crate | Written | Original bytes kept as a prefix | Valid in qpdf | Page count agrees | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|---|
| pdfty | 50 | 50 / 52 | 50 / 52 | 50 / 52 | 2 | 0 | 0 | 3.1 | 24.1 | 8.8 |
| lopdf 0.48 | 52 | 52 / 52 | 52 / 52 | 52 / 52 | 0 | 0 | 0 | 4.2 | 31.5 | 9.8 |
| pdf 0.10 | 51 | 51 / 52 | 0 / 52 | 51 / 52 | 1 | 0 | 0 | 1.3 | 18.7 | 7.9 |

## Merge

Every page of the partner file appended and the whole written anew, over 52 files.

| Crate | Written | Page count is the sum | Valid in qpdf | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|
| pdfty | 52 | 52 / 52 | 52 / 52 | 0 | 0 | 0 | 3.1 | 40.2 | 8.6 |
| pdf_oxide 0.3 | 50 | 50 / 52 | 40 / 52 | 2 | 0 | 0 | 6.0 | 81.0 | 10.3 |

## Open

Agreement is with MuPDF over 52 files, and with qpdf over the 52 it opens.

| Crate | Opened | Page count agrees | Page count agrees with qpdf | First page size agrees | Pages where MuPDF finds none | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|---|---|
| pdfty | 52 | 52 / 52 | 52 / 52 | 52 / 52 | 0 | 0 | 0 | 0 | 0.5 | 2.9 | 7.5 |
| lopdf 0.48 | 52 | 52 / 52 | 52 / 52 | 52 / 52 | 0 | 0 | 0 | 0 | 3.6 | 27.4 | 9.3 |
| pdf 0.10 | 51 | 51 / 52 | 51 / 52 | 51 / 52 | 0 | 1 | 0 | 0 | 0.6 | 8.5 | 7.7 |
| pdf_oxide 0.3 | 51 | 51 / 52 | 51 / 52 | 51 / 52 | 0 | 1 | 0 | 0 | 1.3 | 13.7 | 8.5 |

## Draw

The first, middle and last page of each file at 150 dpi, opening the file included, over the 146 pages a reference drew. A page matches a reference when at most 1% of its pixels differ by more than 64 of 255 in a channel, and passes when it matches either.

| Crate | Drawn | Pass | Match MuPDF | Match PDFium | Accepted differences | Fail where a reference draws | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| pdfty | 146 | 111 / 146 | 111 / 146 | 0 / 146 | 0 | 35 | 0 | 0 | 0 | 15.3 | 18.4 | 23.8 |
| hayro 0.10 | 146 | 0 / 146 | 0 / 146 | 0 / 146 | 0 | 146 | 0 | 0 | 0 | 13.9 | 18.8 | 25.6 |
| pdf_oxide 0.3 | 143 | 0 / 146 | 0 / 146 | 0 / 146 | 0 | 146 | 3 | 0 | 0 | 41.4 | 57.3 | 30.2 |

## Full rewrite

Over 52 files.

| Crate | Rewritten | Valid in qpdf | Page count agrees | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|
| pdfty | 52 | 52 / 52 | 52 / 52 | 0 | 0 | 0 | 2.3 | 22.8 | 8.1 |
| lopdf 0.48 | 52 | 50 / 52 | 52 / 52 | 0 | 0 | 0 | 4.4 | 32.4 | 10.1 |
| pdf 0.10 | 51 | 0 / 52 | 51 / 52 | 1 | 0 | 0 | 1.9 | 20.1 | 7.9 |
| pdf_oxide 0.3 | 51 | 51 / 52 | 51 / 52 | 1 | 0 | 0 | 5.2 | 67.0 | 10.1 |

## Split

The middle page of each file written as a document of its own, over 52 files.

| Crate | Written | One page, its size agrees | Valid in qpdf | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|
| pdfty | 52 | 52 / 52 | 52 / 52 | 0 | 0 | 0 | 2.9 | 19.0 | 8.1 |
| lopdf 0.48 | 52 | 52 / 52 | 50 / 52 | 0 | 0 | 0 | 4.6 | 32.6 | 10.2 |
| pdf_oxide 0.3 | 51 | 51 / 52 | 51 / 52 | 1 | 0 | 0 | 3.7 | 39.0 | 9.7 |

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
| transparency | 0 | 0 | 0 | 0 |
| Type 3 fonts | 0 | 0 | 0 | 0 |
