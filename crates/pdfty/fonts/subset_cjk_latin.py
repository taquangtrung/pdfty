"""Writes ``CjkLatinSerif.cff``: the Latin glyphs of Noto Serif CJK.

A CJK font that a PDF does not embed is commonly drawn with Source Han
Serif, which is Noto Serif CJK under another name. pdfty carries no CJK font, so
it stands in for such a font's printable ASCII glyphs alone, the CIDs every
Adobe CJK collection holds as its proportional Latin. Those glyphs are the
same in every regional subfont of the collection file.

The glyphs are redrawn into a bare, name-keyed CFF font whose glyph names
are the Adobe Glyph List names of their characters, which is how pdfty
finds a substitute's glyphs. The font is licensed under the SIL Open Font
License 1.1 (``LICENSE_OFL``), whose Reserved Font Name "Source" this
subset does not use. Run from the repository root with
``python3 -I crates/pdfty/fonts/subset_cjk_latin.py [source]``.
"""

from __future__ import annotations

import sys
from pathlib import Path

from fontTools.agl import UV2AGL
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.t2CharStringPen import T2CharStringPen
from fontTools.ttLib import TTCollection

__all__ = ["main"]

# ========================================================================
# Constants
# ========================================================================

DEFAULT_SOURCE = Path("/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc")
OUTPUT = Path(__file__).with_name("CjkLatinSerif.cff")
FONT_NAME = "PdftyCjkLatinSerif"
COPYRIGHT = "Copyright 2017-2023 Adobe (http://www.adobe.com/)."
LICENSE = "Licensed under the SIL Open Font License, Version 1.1."

# The printable ASCII characters: CIDs 1 to 95 of every CJK collection.
FIRST_CHAR = 0x20
LAST_CHAR = 0x7E

# ========================================================================
# Functions
# ========================================================================


def main() -> None:
    """Writes the subset from the collection file given, or the default."""
    source = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_SOURCE
    font = TTCollection(str(source)).fonts[0]
    cmap = font.getBestCmap()
    glyph_set = font.getGlyphSet()
    names = [".notdef"]
    charstrings = {".notdef": T2CharStringPen(0, None).getCharString()}
    for char in range(FIRST_CHAR, LAST_CHAR + 1):
        glyph = glyph_set[cmap[char]]
        pen = T2CharStringPen(glyph.width, None)
        glyph.draw(pen)
        name = UV2AGL[char]
        names.append(name)
        charstrings[name] = pen.getCharString()
    builder = FontBuilder(font["head"].unitsPerEm, isTTF=False)
    builder.setupGlyphOrder(names)
    info = {"FullName": FONT_NAME, "Copyright": COPYRIGHT, "Notice": LICENSE}
    builder.setupCFF(FONT_NAME, info, charstrings, {})
    OUTPUT.write_bytes(builder.font["CFF "].compile(builder.font))
    print(f"{OUTPUT}: {OUTPUT.stat().st_size} bytes")


if __name__ == "__main__":
    main()
