"""Fetches the PDF corpora that pdfty is compared on into crates/pdfty-bench/corpora.

Two corpora, each named on the command line:

- ``hayro``: the test PDFs of the hayro renderer, read from its manifests;
  files in its repository are copied and linked ones downloaded, and the
  passwords its manifests give are written to ``hayro/passwords.tsv``.
- ``commoncrawl``: the first 1,000 files of the CC-MAIN-2021-31 PDF corpus
  from Digital Corpora, PDFs gathered from the web.

The files are not kept in git. Run with ``python3 -I crates/pdfty-bench/fetch_corpora.py
hayro commoncrawl`` from the repository root, then compare with
``cargo pdfty-bench compare crates/pdfty-bench/corpora/<name> --task render ...``.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import urllib.request
import zipfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path

# ========================================================================
# Constants
# ========================================================================

CORPORA = Path(__file__).resolve().parent / "corpora"
HAYRO_REPOSITORY = "https://github.com/LaurenzV/hayro"
HAYRO_ASSETS = "https://hayro-assets.dev"
HAYRO_KINDS = ("custom", "pdfbox", "pdfium", "pdfjs", "corpus")
PASSWORDS_FILE = "passwords.tsv"
PASSWORDS_HEADER = "file\tpassword\n"
QUOTES = "'\""
COMMON_CRAWL_ZIP = (
    "https://digitalcorpora.s3.amazonaws.com/corpora/files/"
    "CC-MAIN-2021-31-PDF-UNTRUNCATED/zipfiles/0000-0999/0000.zip"
)
USER_AGENT = "pdf-corpus-fetch"
MAX_FILE_BYTES = 64 << 20
DOWNLOAD_TIMEOUT_SECONDS = 60
DOWNLOAD_THREADS = 8

# ========================================================================
# Data Structures
# ========================================================================


@dataclass(frozen=True)
class Job:
    """One file to gather: copied from `source`, or downloaded from `url`."""

    source: Path | None
    target: Path
    url: str | None


# ========================================================================
# hayro
# ========================================================================


def fetch_hayro() -> None:
    """Gathers hayro's test PDFs into corpora/hayro/<kind>/<id>.pdf."""
    repository = CORPORA / "hayro-repository"
    if not repository.exists():
        subprocess.run(
            ["git", "clone", "-q", "--depth", "1", HAYRO_REPOSITORY, str(repository)],
            check=True,
        )
    tests = repository / "tests"
    jobs = [job for kind in HAYRO_KINDS for job in hayro_jobs(tests, kind)]
    run_jobs(jobs)
    write_hayro_passwords(tests)


def hayro_target(kind: str, ident: str) -> Path:
    """Where the file `ident` of kind `kind` is gathered."""
    return CORPORA / "hayro" / kind / f"{ident.replace('/', '_')}.pdf"


def write_hayro_passwords(tests: Path) -> None:
    """Writes, as a table, the passwords hayro's manifests give their files."""
    lines = [PASSWORDS_HEADER]
    for kind in HAYRO_KINDS:
        entries = json.loads((tests / f"manifest_{kind}.json").read_text())
        for fields in (entry for entry in entries if isinstance(entry, dict) and "password" in entry):
            target = hayro_target(kind, fields["id"])
            name = target.relative_to(CORPORA / "hayro").as_posix()
            lines.append(f"{name}\t{unquote(fields['password'])}\n")
    (CORPORA / "hayro" / PASSWORDS_FILE).write_text("".join(lines), encoding="utf-8")


def unquote(literal: str) -> str:
    """The password a manifest writes between quotes."""
    if len(literal) >= 2 and literal[0] == literal[-1] and literal[0] in QUOTES:
        return literal[1:-1]
    return literal


def hayro_jobs(tests: Path, kind: str) -> list[Job]:
    """The files one of hayro's manifests lists."""
    jobs = []
    for entry in json.loads((tests / f"manifest_{kind}.json").read_text()):
        fields = entry if isinstance(entry, dict) else {"id": entry}
        ident = fields["id"]
        target = hayro_target(kind, ident)
        local = None if fields.get("link") else fields.get("file")
        if local is None:
            jobs.append(Job(None, target, f"{HAYRO_ASSETS}/{kind}/{ident}.pdf"))
        elif kind == "custom":
            jobs.append(Job(tests / local, target, None))
        else:
            source = tests / "pdfs" / kind / local.removeprefix("pdfs/")
            jobs.append(Job(source, target, None))
    return jobs


def run_jobs(jobs: list[Job]) -> None:
    """Gathers every job's file, a few at a time, and reports how it went."""
    with ThreadPoolExecutor(DOWNLOAD_THREADS) as pool:
        results = list(pool.map(run_job, jobs))
    print(Counter(result.split(":")[0] for result in results))
    for job, result in zip(jobs, results, strict=True):
        if result.startswith(("failed", "too big")):
            print(result, job.url or job.source)


def run_job(job: Job) -> str:
    """Gathers one file unless it is there already; says what happened."""
    if job.target.exists():
        return "kept"
    job.target.parent.mkdir(parents=True, exist_ok=True)
    try:
        if job.source is not None:
            shutil.copyfile(job.source, job.target)
            return "copied"
        data = download(job.url or "")
    except OSError as error:
        return f"failed: {type(error).__name__}"
    if len(data) > MAX_FILE_BYTES:
        return "too big"
    job.target.write_bytes(data)
    return "downloaded"


def download(url: str) -> bytes:
    """The body at `url`, read to one byte past the size limit."""
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=DOWNLOAD_TIMEOUT_SECONDS) as response:
        return response.read(MAX_FILE_BYTES + 1)


# ========================================================================
# Common Crawl
# ========================================================================


def fetch_common_crawl() -> None:
    """Unpacks the first Common Crawl zip into corpora/commoncrawl."""
    archive = CORPORA / "commoncrawl-0000.zip"
    if not archive.exists():
        archive.parent.mkdir(parents=True, exist_ok=True)
        headers = {"User-Agent": USER_AGENT}
        request = urllib.request.Request(COMMON_CRAWL_ZIP, headers=headers)
        with urllib.request.urlopen(request) as response, archive.open("wb") as out:
            shutil.copyfileobj(response, out)
    # zipfile drops `..` and leading slashes from member names.
    with zipfile.ZipFile(archive) as files:
        files.extractall(CORPORA / "commoncrawl")
    print(sum(1 for _ in (CORPORA / "commoncrawl").rglob("*.pdf")), "files")


# ========================================================================
# Main
# ========================================================================

FETCHERS = {"commoncrawl": fetch_common_crawl, "hayro": fetch_hayro}


def main(names: list[str]) -> int:
    """Fetches each corpus named; with none, says which there are."""
    unknown = [name for name in names if name not in FETCHERS]
    if not names or unknown:
        print(f"usage: fetch_corpora.py {{{','.join(FETCHERS)}}}...", file=sys.stderr)
        return 2
    for name in names:
        FETCHERS[name]()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
