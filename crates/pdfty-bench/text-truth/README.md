# Text ground truth

Hand-checked pages with the words a reader sees, in the order a reader reads them. Phase 3 of `PLAN.md` is done when PDFty's word accuracy and reading order on this set beat pdf_oxide's and pdftotext's. `pdfty-bench text` reads the set and scores extracted text against it.

## Rules

1. The set is fixed before the first line of the extractor is written, and is never changed to suit the results.
2. A truth file is corrected only when it is wrong about the page. The commit that corrects it says what was wrong, and changes nothing else.
3. Pages are added in batches chosen by the rule below, never one by one after seeing how PDFty does on them.

## Choosing pages

The set holds at least 200 pages, drawn from the corpora that `crates/pdfty-bench/fetch_corpora.py` fetches. At least 30 pages each have two or more columns, a table, right-to-left text, and CJK text; at least 20 each have hyphenation and ligatures; the rest are plain. A page counts toward every category it shows. Within a category, candidate pages are listed first and then drawn at random, and the seed of the draw is written in the commit that adds the batch.

## Files

`pages.tsv` lists the pages, one tab-separated line each after a header, with lines starting with `#` ignored:

| Column | Holds |
|---|---|
| `id` | The page's name: lowercase letters, digits and hyphens |
| `file` | The PDF, as a path under `crates/pdfty-bench/corpora` |
| `sha256` | The SHA-256 of the PDF, so a changed file is noticed |
| `page` | The page, numbered from 1 as viewers number it |
| `categories` | What makes the page hard, comma-separated |
| `checked` | Who checked the page, and the date |

The categories are `plain`, `columns`, `table`, `rtl`, `cjk`, `hyphenation` and `ligatures`.

`pages/<id>.txt` holds the page's text in UTF-8, one line of the page per line, in reading order, with a blank line between blocks. The text is written as follows:

- Text that is not shown is left out: invisible text, text clipped away, text the same color as what lies under it.
- Running headers come first and footers and page numbers last, each as its own block.
- Columns are read top to bottom, one column after another, in the direction of the script.
- A table is read row by row, each cell in reading direction, one cell per line.
- A word broken across lines with a hyphen is written once, whole, on the line where it starts. A hyphen that belongs to the word stays.
- Ligatures are written as their letters: `fi`, not U+FB01.
- Right-to-left text is written in logical order, the order it is read, not the order its glyphs are drawn.
- CJK text is written as it appears, without spaces added.

## Checking a page

`crates/pdfty-bench/draw_text_truth.py` lists the candidate pages, draws them by the rule above with a seed, and writes the pdftotext and MuPDF drafts of each page under `drafts/`; its docstring gives the steps. A draft is made from the text pdftotext and MuPDF extract, then corrected by eye against the page drawn at 150 dpi, word by word. A second person reads the corrected file against the drawn page before the line is added to `pages.tsv`, and both names go in `checked`.

## Scores

Text is cut into words at whitespace, and each character of the CJK scripts, which are written without spaces, counts as a word of its own; Korean keeps its spaced words whole.

- **Precision** is the share of extracted words the truth has, and **recall** the share of the truth's words extracted, each word counted as often as it occurs. Their harmonic mean is the **word accuracy**.
- **Reading order** is the length of the longest common subsequence of the two word sequences over the number of words matched: 1 when every matched word comes in the truth's order.

A page with no words in either text scores 1 on every measure.
