# Comparison: phase2-draw-text

14 files, of which MuPDF finds pages in 13. Agreement is with MuPDF, on those files; "Pages where MuPDF finds none" counts the others a crate recovers pages from.

Each file runs 5 time(s) per crate and task, in a child process capped at 1024 MiB and 30 s; times are medians. A crash is a panic, an abort or the memory cap.

## Draw the first page

At 150 dpi, opening the file included. A page matches MuPDF's drawing when at most 1% of its pixels differ by more than 64 of 255 in a channel.

| Crate | Drawn | Matches MuPDF | Fails where MuPDF draws | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|
| pdfty | 14 | 11 / 13 | 0 | 0 | 0 | 0 | 13.8 | 16.6 | 23.6 |
| hayro 0.10 | 13 | 11 / 13 | 0 | 1 | 0 | 0 | 14.2 | 15.6 | 25.6 |
| pdf_oxide 0.3 | 14 | 8 / 13 | 0 | 0 | 0 | 0 | 39.1 | 61.6 | 31.8 |
