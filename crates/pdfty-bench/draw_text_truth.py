"""Draws the pages of the text ground truth and drafts their text.

The rules are in ``crates/pdfty-bench/text-truth/README.md``; this script does the parts a
machine can, in two steps run from the repository root:

- ``candidates``: reads up to ten pages of every file in the corpora with
  pdftotext and tags each page with the categories it seems to show, into
  ``crates/pdfty-bench/text-truth/candidates.tsv``. The tags only choose candidates; the
  checker decides a page's categories.
- ``draw --seed N``: shuffles the candidates of each category with the seed,
  rarest category first, and takes pages until each category's quota is met,
  then plain pages up to the total, with spares for pages the checkers
  reject. It writes ``crates/pdfty-bench/text-truth/drafts.tsv`` and, for each page, a
  draft from pdftotext and one from MuPDF under ``crates/pdfty-bench/text-truth/drafts``.

A checker corrects a draft by eye against the drawn page, moves it to
``pages/<id>.txt``, and adds its line to ``pages.tsv``. The seed goes in the
commit that adds the batch. Run with ``python3 -I crates/pdfty-bench/draw_text_truth.py
candidates`` and then ``python3 -I crates/pdfty-bench/draw_text_truth.py draw --seed N``.
"""

from __future__ import annotations

import argparse
import hashlib
import random
import re
import subprocess
import sys
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from html.parser import HTMLParser
from itertools import pairwise
from pathlib import Path

# ========================================================================
# Constants
# ========================================================================

BENCH = Path(__file__).resolve().parent
CORPORA = BENCH / "corpora"
TRUTH = BENCH / "text-truth"
CANDIDATES_FILE = TRUTH / "candidates.tsv"
DRAFTS_FILE = TRUTH / "drafts.tsv"
DRAFTS_DIR = TRUTH / "drafts"
CORPUS_NAMES = ("commoncrawl", "hayro")
CANDIDATES_HEADER = "file\tsha256\tpage\tcategories\twords\n"
DRAFTS_HEADER = "id\tfile\tsha256\tpage\tcategories\tspare\n"

PAGES_PER_FILE_READ = 10
PAGES_PER_FILE_DRAWN = 2
MIN_WORDS = 50
TOTAL_PAGES = 200
SPARE_SHARE = 0.2
# The README's quotas, rarest category first, so pages that show several
# categories are taken for the scarce one.
QUOTAS = (
    ("rtl", 30),
    ("cjk", 30),
    ("table", 30),
    ("columns", 30),
    ("hyphenation", 20),
    ("ligatures", 20),
)
PLAIN = "plain"

TOOL_TIMEOUT_SECONDS = 30
READ_THREADS = 16
# The characters of a script that a page must hold to show it.
MIN_SCRIPT_CHARS = 20
RTL_RANGES = ((0x0590, 0x08FF), (0xFB1D, 0xFDFF), (0xFE70, 0xFEFF))
CJK_RANGES = (
    (0x3000, 0x30FF),
    (0x3400, 0x4DBF),
    (0x4E00, 0x9FFF),
    (0xAC00, 0xD7AF),
    (0xF900, 0xFAFF),
    (0xFF00, 0xFFEF),
)
LIGATURE_RANGE = (0xFB00, 0xFB06)
# A table row in pdftotext's layout mode: three gaps of this many spaces.
TABLE_GAP = re.compile(r"\S {3,}(?=\S)")
TABLE_GAPS_PER_ROW = 3
TABLE_ROWS = 5
# Columns: blocks of this many lines side by side.
COLUMN_BLOCK_LINES = 3
HYPHENATED_LINE = re.compile(r"[^\W\d_]-$")
ID_UNSAFE = re.compile(r"[^a-z0-9]+")

# ========================================================================
# Data Structures
# ========================================================================


@dataclass(frozen=True)
class Candidate:
    """One page that holds enough text, and the categories it seems to show."""

    categories: tuple[str, ...]
    file: str
    page: int
    sha256: str
    words: int


@dataclass(frozen=True)
class Block:
    """A block of text pdftotext found, by its box and its lines."""

    lines: int
    x_max: float
    x_min: float
    y_max: float
    y_min: float


class BboxReader(HTMLParser):
    """Reads the blocks and the lines of pdftotext's ``-bbox-layout`` output."""

    def __init__(self) -> None:
        super().__init__()
        self.blocks: list[Block] = []
        self.lines: list[str] = []
        self._block: dict[str, str] | None = None
        self._block_lines = 0
        self._words: list[str] | None = None
        self._in_word = False

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if tag == "block":
            self._block = {key: value or "" for key, value in attrs}
            self._block_lines = 0
        elif tag == "line":
            self._words = []
            self._block_lines += 1
        elif tag == "word":
            self._in_word = True

    def handle_endtag(self, tag: str) -> None:
        if tag == "block" and self._block is not None:
            box = {
                key: float(self._block[key]) for key in ("xmin", "xmax", "ymin", "ymax")
            }
            self.blocks.append(
                Block(
                    self._block_lines,
                    box["xmax"],
                    box["xmin"],
                    box["ymax"],
                    box["ymin"],
                )
            )
            self._block = None
        elif tag == "line" and self._words is not None:
            self.lines.append(" ".join(self._words))
            self._words = None
        elif tag == "word":
            self._in_word = False

    def handle_data(self, data: str) -> None:
        if self._in_word and self._words is not None:
            self._words.append(data.strip())


# ========================================================================
# Candidates
# ========================================================================


def find_candidates() -> None:
    """Tags the pages of every corpus file and writes candidates.tsv."""
    files = sorted(
        path
        for name in CORPUS_NAMES
        for path in (CORPORA / name).rglob("*")
        if path.suffix.lower() == ".pdf"
    )
    if not files:
        sys.exit(f"no PDFs under {CORPORA}; run crates/pdfty-bench/fetch_corpora.py first")
    with ThreadPoolExecutor(READ_THREADS) as pool:
        per_file = list(pool.map(file_candidates, files))
    candidates = [candidate for found in per_file for candidate in found]
    with CANDIDATES_FILE.open("w", encoding="utf-8") as out:
        out.write(CANDIDATES_HEADER)
        for candidate in candidates:
            categories = ",".join(candidate.categories)
            out.write(
                f"{candidate.file}\t{candidate.sha256}\t{candidate.page}\t"
                f"{categories}\t{candidate.words}\n"
            )
    print(f"{len(candidates)} pages from {len(files)} files in {CANDIDATES_FILE}")
    for category, _ in (*QUOTAS, (PLAIN, 0)):
        count = sum(category in candidate.categories for candidate in candidates)
        print(f"  {category}: {count}")


def file_candidates(path: Path) -> list[Candidate]:
    """The candidate pages of one file; none if pdftotext cannot read it."""
    pages = page_count(path)
    if pages is None:
        return []
    sha256 = hashlib.sha256(path.read_bytes()).hexdigest()
    file = path.relative_to(CORPORA).as_posix()
    found = []
    for page in range(1, min(pages, PAGES_PER_FILE_READ) + 1):
        bbox = run_tool(
            ["pdftotext", "-bbox-layout", *page_range(page), str(path), "-"]
        )
        layout = run_tool(["pdftotext", "-layout", *page_range(page), str(path), "-"])
        if bbox is None or layout is None:
            continue
        reader = BboxReader()
        reader.feed(bbox)
        words = sum(len(line.split()) for line in reader.lines)
        if words < MIN_WORDS:
            continue
        categories = page_categories(reader, layout) or (PLAIN,)
        found.append(Candidate(categories, file, page, sha256, words))
    return found


def page_categories(reader: BboxReader, layout: str) -> tuple[str, ...]:
    """The categories a page's text seems to show, in the quotas' order."""
    text = "\n".join(reader.lines)
    shown = {
        "rtl": count_in_ranges(text, RTL_RANGES) >= MIN_SCRIPT_CHARS,
        "cjk": count_in_ranges(text, CJK_RANGES) >= MIN_SCRIPT_CHARS,
        "table": is_table(layout),
        "columns": has_columns(reader.blocks),
        "hyphenation": is_hyphenated(reader.lines),
        "ligatures": count_in_ranges(text, (LIGATURE_RANGE,)) > 0,
    }
    return tuple(category for category, _ in QUOTAS if shown[category])


def count_in_ranges(text: str, ranges: tuple[tuple[int, int], ...]) -> int:
    """The characters of `text` that fall in any of `ranges`."""
    return sum(any(low <= ord(char) <= high for low, high in ranges) for char in text)


def is_table(layout: str) -> bool:
    """Whether enough lines of the layout text read as table rows."""
    rows = sum(
        len(TABLE_GAP.findall(line)) >= TABLE_GAPS_PER_ROW
        for line in layout.splitlines()
    )
    return rows >= TABLE_ROWS


def has_columns(blocks: list[Block]) -> bool:
    """Whether two blocks of several lines stand side by side."""
    tall = [block for block in blocks if block.lines >= COLUMN_BLOCK_LINES]
    return any(
        left.x_max <= right.x_min
        and left.y_min < right.y_max
        and right.y_min < left.y_max
        for left in tall
        for right in tall
    )


def is_hyphenated(lines: list[str]) -> bool:
    """Whether a line ends in a hyphen after a letter and the next starts lowercase."""
    return any(
        HYPHENATED_LINE.search(line) and following[:1].islower()
        for line, following in pairwise(lines)
    )


# ========================================================================
# Draw
# ========================================================================


def draw(seed: int) -> None:
    """Draws the pages with `seed` and writes their drafts."""
    candidates = read_candidates()
    rng = random.Random(seed)
    chosen: list[Candidate] = []
    per_file: dict[str, int] = {}

    def take(pool: list[Candidate], enough: Callable[[], bool]) -> None:
        shuffled = sorted(pool, key=lambda candidate: (candidate.file, candidate.page))
        rng.shuffle(shuffled)
        for candidate in shuffled:
            if enough():
                return
            if (
                candidate in chosen
                or per_file.get(candidate.file, 0) >= PAGES_PER_FILE_DRAWN
            ):
                continue
            chosen.append(candidate)
            per_file[candidate.file] = per_file.get(candidate.file, 0) + 1

    with_spares = 1 + SPARE_SHARE
    for category, quota in QUOTAS:
        wanted = round(quota * with_spares)
        pool = [
            candidate for candidate in candidates if category in candidate.categories
        ]
        take(pool, has_enough(chosen, category, wanted))
    total = round(TOTAL_PAGES * with_spares)
    take(
        [candidate for candidate in candidates if PLAIN in candidate.categories],
        lambda: len(chosen) >= total,
    )
    write_drafts(chosen, seed)
    for category, quota in QUOTAS:
        count = sum(category in candidate.categories for candidate in chosen)
        short = "" if count >= quota else f", short of {quota}"
        print(f"  {category}: {count}{short}")
    print(f"{len(chosen)} pages drawn with seed {seed} into {DRAFTS_FILE}")


def has_enough(
    chosen: list[Candidate], category: str, wanted: int
) -> Callable[[], bool]:
    """Whether the pages chosen so far show `category` `wanted` times."""
    return lambda: (
        sum(category in candidate.categories for candidate in chosen) >= wanted
    )


def read_candidates() -> list[Candidate]:
    """The pages candidates.tsv lists."""
    if not CANDIDATES_FILE.exists():
        sys.exit(f"no {CANDIDATES_FILE}; run the candidates step first")
    candidates = []
    lines = CANDIDATES_FILE.read_text(encoding="utf-8").splitlines()
    for line in lines[1:]:
        file, sha256, page, categories, words = line.split("\t")
        candidates.append(
            Candidate(tuple(categories.split(",")), file, int(page), sha256, int(words))
        )
    return candidates


def write_drafts(chosen: list[Candidate], seed: int) -> None:
    """Writes drafts.tsv, the first share of pages as the batch and the rest
    as spares, and each page's drafts from pdftotext and MuPDF."""
    DRAFTS_DIR.mkdir(exist_ok=True)
    batch = round(len(chosen) / (1 + SPARE_SHARE))
    with DRAFTS_FILE.open("w", encoding="utf-8") as out:
        out.write(
            f"# Drawn with seed {seed}; spares replace rejected pages in order.\n"
        )
        out.write(DRAFTS_HEADER)
        for index, candidate in enumerate(chosen):
            page_id = draft_id(candidate)
            spare = "yes" if index >= batch else "no"
            categories = ",".join(candidate.categories)
            out.write(
                f"{page_id}\t{candidate.file}\t{candidate.sha256}\t{candidate.page}\t"
                f"{categories}\t{spare}\n"
            )
            path = str(CORPORA / candidate.file)
            pages = page_range(candidate.page)
            drafts = {
                "pdftotext": run_tool(
                    ["pdftotext", "-enc", "UTF-8", *pages, path, "-"]
                ),
                "mupdf": run_tool(
                    [
                        "mutool",
                        "draw",
                        "-q",
                        "-F",
                        "txt",
                        "-o",
                        "-",
                        path,
                        str(candidate.page),
                    ]
                ),
            }
            for tool, text in drafts.items():
                (DRAFTS_DIR / f"{page_id}.{tool}.txt").write_text(
                    text or "", encoding="utf-8"
                )


def draft_id(candidate: Candidate) -> str:
    """The page's id: its file and page in lowercase letters, digits and hyphens."""
    stem = candidate.file.rsplit(".", 1)[0].lower()
    return f"{ID_UNSAFE.sub('-', stem).strip('-')}-p{candidate.page}"


# ========================================================================
# Tools
# ========================================================================


def page_count(path: Path) -> int | None:
    """The file's page count by pdfinfo, or None if it cannot read the file."""
    info = run_tool(["pdfinfo", str(path)])
    if info is None:
        return None
    match = re.search(r"^Pages:\s+(\d+)", info, re.MULTILINE)
    return int(match.group(1)) if match else None


def page_range(page: int) -> list[str]:
    """pdftotext's arguments for one page."""
    return ["-f", str(page), "-l", str(page)]


def run_tool(command: list[str]) -> str | None:
    """The tool's output, or None if it fails or runs past the time limit."""
    try:
        finished = subprocess.run(
            command, capture_output=True, timeout=TOOL_TIMEOUT_SECONDS, check=False
        )
    except subprocess.TimeoutExpired:
        return None
    if finished.returncode != 0:
        return None
    return finished.stdout.decode("utf-8", errors="replace")


# ========================================================================
# Main
# ========================================================================


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    steps = parser.add_subparsers(dest="step", required=True)
    steps.add_parser("candidates", help="tag the pages of the corpora")
    draw_parser = steps.add_parser("draw", help="draw the pages and write drafts")
    draw_parser.add_argument("--seed", type=int, required=True)
    args = parser.parse_args()
    if args.step == "candidates":
        find_candidates()
    else:
        draw(args.seed)


if __name__ == "__main__":
    main()
