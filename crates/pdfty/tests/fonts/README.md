# Test fonts

Cut from the Noto fonts with fontTools, under the SIL Open Font License in `LICENSE_OFL`:

- `NotoSansAscii.ttf`: Noto Sans Regular, TrueType outlines, the printable ASCII characters and `é`, whose glyph is a composite.
- `NotoSansCjkFew.otf`: Noto Sans CJK JP Regular, CID-keyed CFF outlines, the characters of `Hello 日本語`.

Each was made with `pyftsubset` and the options `--layout-features= --no-hinting`. Two more keep layout features, for shaping:

- `NotoSansKernLiga.ttf`: Noto Sans Regular, the characters of `AVfi To.`, made with `--layout-features=kern,liga --no-hinting`: `AV` and `To` kern, and `fi` is a ligature.
- `NotoSansDevanagariFew.ttf`: Noto Sans Devanagari Regular, the characters of `किक्ष`, made with `--layout-features=* --no-hinting`: the vowel sign of `कि` goes before its consonant, and `क्ष` is one conjunct glyph.
