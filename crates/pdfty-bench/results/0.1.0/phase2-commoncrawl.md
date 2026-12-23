# Comparison: phase2-commoncrawl

1000 files, of which MuPDF finds pages in 996. Agreement is with MuPDF, on those files; "Pages where MuPDF finds none" counts the others a crate recovers pages from.

Each file runs 3 time(s) per crate and task, in a child process capped at 1024 MiB and 30 s; times are medians. A crash is a panic, an abort or the memory cap.

## Draw the first page

At 150 dpi, opening the file included. A page matches MuPDF's drawing when at most 1% of its pixels differ by more than 64 of 255 in a channel.

| Crate | Drawn | Matches MuPDF | Fails where MuPDF draws | Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |
|---|---|---|---|---|---|---|---|---|---|
| pdfty | 996 | 709 / 996 | 0 | 4 | 0 | 0 | 19.3 | 94.0 | 24.8 |
| hayro 0.10 | 996 | 666 / 996 | 0 | 4 | 0 | 0 | 17.2 | 70.5 | 27.0 |
