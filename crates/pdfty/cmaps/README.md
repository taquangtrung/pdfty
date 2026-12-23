# Predefined CMaps

The `cjk-cmaps` feature of `pdfty` embeds `cmaps.bin` into the build. It holds the predefined CMaps of ISO 32000-2 for Chinese, Japanese and Korean fonts, and the map from CIDs to Unicode of each of their character collections (CNS1, GB1, Japan1 and Korea1).

They are Adobe's, from its [cmap-resources](https://github.com/adobe-type-tools/cmap-resources) and [mapping-resources-pdf](https://github.com/adobe-type-tools/mapping-resources-pdf) repositories, under the BSD-3-Clause license in `LICENSE_BSD`. `pack_cmaps.py` packs them, and its first lines describe the format.
