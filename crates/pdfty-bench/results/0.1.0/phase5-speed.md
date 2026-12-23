# Drawing speed: phase5-speed

224 pages of the Common Crawl set (every tenth page the drawing comparison scores), each opened and drawn at 150 dpi in-process, one thread, the median of 3 runs after a warm-up run. Measured on 2026-12-22 with eight fuzz targets running on the same 28-core machine, the same for all three renderers. Per-page times are in `phase5-speed.tsv`.

| Renderer | Total | Median page | p95 page |
|---|---|---|---|
| pdfty 0.1.0 | 12.71 s | 22.9 ms | 190.3 ms |
| PDFium 159.0.8149.0 (pypdfium2 5.15.2) | 6.56 s | 15.0 ms | 116.9 ms |
| pdf.js 5.7.284 (Node 22, @napi-rs/canvas) | 50.64 s | 74.8 ms | 634.0 ms |

pdfty takes 0.25 times as long as pdf.js, against a target of at most 1.5, and 1.94 times as long as PDFium, against a target of at most 3. Page by page, the median ratio is 1.50 to PDFium and 0.28 to pdf.js.
