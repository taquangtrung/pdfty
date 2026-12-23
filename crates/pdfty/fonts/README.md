# Substitute fonts

The `standard-fonts` feature of `pdfty`, which `render` turns on, embeds these fonts into the build.

## Standard 14

These Type 1 fonts stand in for the standard 14 fonts, and for other common fonts, when a PDF names one without embedding it. They are metric-compatible with the fonts they replace, so text keeps its layout.

Their copyright notice and their BSD-3-Clause license are in `LICENSE_BSD`.

## CJK Latin

`CjkLatinSerif.cff` stands in for a font of an Adobe CJK collection (CNS1, GB1, Japan1, Korea1) that a PDF names without embedding it. Such fonts are commonly drawn with Source Han Serif. This file holds only that face's 95 printable ASCII glyphs, the Latin CIDs 1 to 95 that every collection shares, so a page's Latin text keeps its usual look while its CJK glyphs are left out.

`subset_cjk_latin.py` redraws those glyphs from Noto Serif CJK Regular, the same design as Source Han Serif, into a name-keyed CFF font named `PdftyCjkLatinSerif`, which keeps clear of the Reserved Font Name "Source". It is distributed under the SIL Open Font License 1.1 in `LICENSE_OFL`.
