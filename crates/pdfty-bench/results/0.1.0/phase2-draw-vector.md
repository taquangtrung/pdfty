# Comparison: phase2-draw-vector

11 files, of which MuPDF finds pages in 11. Agreement is with MuPDF, on those files; "Pages where MuPDF finds none" counts the others a crate recovers pages from.

Each file runs 5 time(s) per crate and task, in a child process capped at 1024 MiB and 30 s; times are medians. A crash is a panic, an abort or the memory cap.

## Draw the first page

At 150 dpi, opening the file included. A page matches MuPDF's drawing when at most 1% of its pixels differ by more than 64 of 255 in a channel.

| Crate | Drawn | Matches MuPDF | Fails where MuPDF draws | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|
| pdfty | 11 | 11 / 11 | 0 | 0 | 0 | 0 | 0.8 | 3.5 | 8.7 |
| hayro 0.10 | 11 | 11 / 11 | 0 | 0 | 0 | 0 | 0.7 | 3.3 | 9.1 |
| pdf_oxide 0.3 | 11 | 11 / 11 | 0 | 0 | 0 | 0 | 20.4 | 23.0 | 10.9 |
