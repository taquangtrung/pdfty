"""Writes ``cmaps.bin``: Adobe's predefined CJK CMaps, packed for pdfty.

The sources are checkouts of Adobe's ``cmap-resources`` and
``mapping-resources-pdf`` repositories, under the BSD-3-Clause license in
``LICENSE_BSD``. Run from the repository root with
``python3 -I crates/pdfty/cmaps/pack_cmaps.py <cmap-resources> <mapping-resources-pdf>``.

The file holds the count of CMaps, a directory entry for each in name order,
then each CMap's data, compressed with zlib by itself so that a CMap is read
without the others. Every number is a variable-length integer: seven bits a
byte, the lowest first, the top bit set on all but the last byte.

An entry holds the name's length and bytes, one more than the index of the
CMap it uses (0 for none), and its data's compressed length. The data holds
the code space ranges (count, then length, low and high of each), the CID
ranges, and the texts of more than one UTF-16 unit (count, then the step from
the last CID, the unit count and the units of each). The CID ranges of each
code length from one to four bytes are a count, then three columns: how far
each range starts past the end of the last, how many more codes it holds, and
how far its first CID lies from the one after the last range's, zigzag coded.
A ``-UCS2`` map goes from CIDs to text, so its "CIDs" are UTF-16 units.
"""

from __future__ import annotations

import re
import sys
import zlib
from dataclasses import dataclass, field
from pathlib import Path

__all__ = ["main"]

# ========================================================================
# Constants
# ========================================================================

OUTPUT = Path(__file__).with_name("cmaps.bin")

# The predefined CMaps of ISO 32000-2, table 116, but the Identity ones,
# which are built in; the half-width UniJIS ones; and each collection's map
# from CIDs to Unicode.
NAMES = """
83pv-RKSJ-H 90ms-RKSJ-H 90ms-RKSJ-V 90msp-RKSJ-H 90msp-RKSJ-V 90pv-RKSJ-H
Add-RKSJ-H Add-RKSJ-V Adobe-CNS1-UCS2 Adobe-GB1-UCS2 Adobe-Japan1-UCS2
Adobe-Korea1-UCS2 B5pc-H B5pc-V CNS-EUC-H CNS-EUC-V ETen-B5-H ETen-B5-V
ETenms-B5-H ETenms-B5-V EUC-H EUC-V Ext-RKSJ-H Ext-RKSJ-V GB-EUC-H GB-EUC-V
GBK-EUC-H GBK-EUC-V GBK2K-H GBK2K-V GBKp-EUC-H GBKp-EUC-V GBpc-EUC-H
GBpc-EUC-V H HKscs-B5-H HKscs-B5-V KSC-EUC-H KSC-EUC-V KSCms-UHC-H
KSCms-UHC-HW-H KSCms-UHC-HW-V KSCms-UHC-V KSCpc-EUC-H UniCNS-UCS2-H
UniCNS-UCS2-V UniCNS-UTF16-H UniCNS-UTF16-V UniGB-UCS2-H UniGB-UCS2-V
UniGB-UTF16-H UniGB-UTF16-V UniJIS-UCS2-H UniJIS-UCS2-HW-H UniJIS-UCS2-HW-V
UniJIS-UCS2-V UniJIS-UTF16-H UniJIS-UTF16-V UniKS-UCS2-H UniKS-UCS2-V
UniKS-UTF16-H UniKS-UTF16-V V
""".split()

MAX_CODE_LEN = 4
SECTION = re.compile(r"begin(codespacerange|cidrange|cidchar|bfrange|bfchar)\b(.*?)end\1\b", re.DOTALL)
USE_CMAP = re.compile(r"/(\S+)\s+usecmap\b")
TOKEN = re.compile(r"<([0-9A-Fa-f\s]*)>|(\d+)|(\[)|(\])")

# ========================================================================
# Data Structures
# ========================================================================


@dataclass
class CMap:
    """One CMap file's own mappings."""

    base: str | None = None
    codespaces: list[tuple[int, int, int]] = field(default_factory=list)
    """Each range's code length, low and high."""
    ranges: dict[int, list[tuple[int, int, int]]] = field(default_factory=dict)
    """By code length, each range's low, high and first CID or UTF-16 unit."""
    texts: list[tuple[int, list[int]]] = field(default_factory=list)
    """Each CID whose text is more than one UTF-16 unit, and the units."""


# ========================================================================
# Functions
# ========================================================================


def read_cmap(text: str) -> CMap:
    """Reads a CMap file."""
    text = re.sub(r"%.*", "", text)
    cmap = CMap()
    if match := USE_CMAP.search(text):
        cmap.base = match[1]
    for section in SECTION.finditer(text):
        read_section(cmap, section[1], section[2])
    for ranges in cmap.ranges.values():
        ranges.sort()
    cmap.texts.sort()
    return cmap


def read_section(cmap: CMap, kind: str, body: str) -> None:
    """Adds the mappings of one ``begin``/``end`` section to ``cmap``."""
    tokens: list[bytes | int] = []
    for code, cid, opened, closed in TOKEN.findall(body):
        if opened or closed:
            sys.exit("a bfrange with an array: not in Adobe's files")
        tokens.append(int(cid) if cid else bytes.fromhex(code))
    step = 3 if kind in ("cidrange", "bfrange") else 2
    for start in range(0, len(tokens), step):
        low = tokens[start]
        high = low if kind.endswith("char") else tokens[start + 1]
        length, first, last = len(low), int.from_bytes(low), int.from_bytes(high)
        if kind == "codespacerange":
            cmap.codespaces.append((length, first, last))
            continue
        target = tokens[start + step - 1]
        if isinstance(target, int):
            cmap.ranges.setdefault(length, []).append((first, last, target))
            continue
        units = [int.from_bytes(target[at : at + 2]) for at in range(0, len(target), 2)]
        if len(units) == 1:
            cmap.ranges.setdefault(length, []).append((first, last, units[0]))
        else:
            cmap.texts += [(cid, [*units[:-1], units[-1] + cid - first]) for cid in range(first, last + 1)]


def merged(ranges: list[tuple[int, int, int]]) -> list[tuple[int, int, int]]:
    """``ranges`` with each run that carries on from the last joined to it.

    A range stops where the last byte of its codes does, so a long run of
    codes is written as many ranges.
    """
    out: list[tuple[int, int, int]] = []
    for low, high, cid in ranges:
        if out and low <= out[-1][1]:
            sys.exit(f"ranges overlap at {low:x}")
        if out and low == out[-1][1] + 1 and cid == out[-1][2] + low - out[-1][0]:
            out[-1] = (out[-1][0], high, out[-1][2])
        else:
            out.append((low, high, cid))
    return out


def varint(value: int) -> bytes:
    """``value`` as a variable-length integer."""
    out = bytearray()
    while value > 0x7F:
        out.append(value & 0x7F | 0x80)
        value >>= 7
    out.append(value)
    return bytes(out)


def zigzag(value: int) -> int:
    """``value`` as an unsigned number that is small when it is near zero."""
    return value * 2 if value >= 0 else -value * 2 - 1


def pack(cmap: CMap) -> bytes:
    """The data of ``cmap``, before compression."""
    numbers = [len(cmap.codespaces)]
    for codespace in cmap.codespaces:
        numbers += codespace
    for length in range(1, MAX_CODE_LEN + 1):
        gaps, widths, steps = [], [], []
        next_code = next_cid = 0
        for low, high, cid in merged(cmap.ranges.get(length, [])):
            gaps.append(low - next_code)
            widths.append(high - low)
            steps.append(zigzag(cid - next_cid))
            next_code, next_cid = high + 1, cid + high - low + 1
        numbers += [len(gaps), *gaps, *widths, *steps]
    numbers.append(len(cmap.texts))
    last = 0
    for cid, units in cmap.texts:
        numbers += [cid - last, len(units), *units]
        last = cid
    return b"".join(map(varint, numbers))


def main() -> None:
    """Packs every CMap of `NAMES` from the source directories."""
    if len(sys.argv) != 3:
        sys.exit("usage: pack_cmaps.py <cmap-resources> <mapping-resources-pdf>")
    paths = [path for source in sys.argv[1:] for path in Path(source).rglob("*") if path.is_file()]
    # A current file goes before a deprecated one of the same name.
    paths.sort(key=lambda path: "deprecated" not in path.parts)
    files = {path.name: path for path in paths}
    names = sorted(NAMES, key=str.encode)
    entries, data = [varint(len(names))], []
    for name in names:
        cmap = read_cmap(files[name].read_text(encoding="latin-1"))
        packed = zlib.compress(pack(cmap), 9)
        base = names.index(cmap.base) + 1 if cmap.base else 0
        entries.append(varint(len(name)) + name.encode() + varint(base) + varint(len(packed)))
        data.append(packed)
    OUTPUT.write_bytes(b"".join(entries + data))
    print(f"{OUTPUT}: {len(names)} CMaps, {OUTPUT.stat().st_size} bytes")


if __name__ == "__main__":
    main()
