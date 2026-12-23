//! The external tools the comparison leans on: MuPDF, qpdf and PDFium.
//!
//! Each is found once and its version recorded in the report, so a run says
//! exactly what judged it. A tool that is missing is reported as such: the
//! checks that need it are left out of the tables and the run goes on,
//! because a missing judge is a fact about the machine, not about pdfty.
//! MuPDF is the one the comparison cannot do without.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Result, bail};

use crate::child::{Caps, ChildEnd, run_capped};

// ========================================================================
// Constants
// ========================================================================

const MUPDF: &str = "mutool";
const PYTHON: &str = "python3";
const QPDF: &str = "qpdf";
/// What prints the versions `pypdfium2` carries, as one line.
const PDFIUM_VERSION: &str = "import pypdfium2 as p; print('pypdfium2 ' + str(p.PYPDFIUM_INFO) + ', PDFium ' + str(p.PDFIUM_INFO).split('@')[0])";
/// Draws one page of one file as a PPM over MuPDF's pixel grid: the path, the page from 0, the password,
/// the output path, then the width and height. Never a scale: pypdfium2 rounds `size * scale` up, and a
/// scale of 150/72 makes 792 pt into 1651 pixels where MuPDF draws 1650, a grid no crate is drawn on.
pub(crate) const PDFIUM_DRAW: &str = r#"
import sys
import pypdfium2 as pdfium
from pypdfium2 import raw as pdfium_c
path, page, password, output, width, height = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4], int(sys.argv[5]), int(sys.argv[6])
document = pdfium.PdfDocument(path, password=password)
bitmap = pdfium.PdfBitmap.new_native(width, height, pdfium_c.FPDFBitmap_BGR)
bitmap.fill_rect((255, 255, 255, 255), 0, 0, width, height)
pdfium_c.FPDF_RenderPageBitmap(bitmap, document[page], 0, 0, width, height, 0, pdfium_c.FPDF_ANNOT)
bitmap.to_pil().save(output, format="PPM")
"#;

// ========================================================================
// Data Structures
// ========================================================================

/// The tools of one run.
#[derive(Debug)]
pub(crate) struct Tools {
    /// MuPDF, the reference for pages and drawings; always there.
    pub(crate) mupdf: Tool,
    /// PDFium through `python3` and `pypdfium2`, the second reference for
    /// drawings.
    pub(crate) pdfium: Option<Tool>,
    /// qpdf, the reference for structure.
    pub(crate) qpdf: Option<Tool>,
}

/// A tool that was found.
#[derive(Debug)]
pub(crate) struct Tool {
    /// The command to run.
    pub(crate) path: PathBuf,
    /// The tool and its version, for the report.
    pub(crate) version: String,
}

// ========================================================================
// Tools
// ========================================================================

impl Tools {
    /// Finds the tools, each at the given path when there is one and on the
    /// `PATH` otherwise. Fails only without MuPDF.
    pub(crate) fn discover(mupdf: Option<PathBuf>, qpdf: Option<PathBuf>, python: Option<PathBuf>) -> Result<Self> {
        let mupdf_path = mupdf.unwrap_or_else(|| PathBuf::from(MUPDF));
        let Some(mupdf) = found(&mupdf_path, &["-v"], true) else {
            bail!("mutool (MuPDF) is needed: install it, or pass --mupdf <path>");
        };
        let qpdf = qpdf.unwrap_or_else(|| PathBuf::from(QPDF));
        let pdfium = python.unwrap_or_else(|| PathBuf::from(PYTHON));
        Ok(Self {
            mupdf,
            pdfium: found(&pdfium, &["-c", PDFIUM_VERSION], false),
            qpdf: found(&qpdf, &["--version"], true),
        })
    }

    /// The tools and their versions, for the report's header.
    pub(crate) fn describe(&self) -> Vec<String> {
        let mut lines = vec![format!("MuPDF {}", self.mupdf.version)];
        if let Some(qpdf) = &self.qpdf {
            lines.push(format!("qpdf {}", qpdf.version));
        }
        if let Some(pdfium) = &self.pdfium {
            lines.push(pdfium.version.clone());
        }
        lines
    }

    /// What is missing and what it costs, for the report.
    pub(crate) fn missing(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.qpdf.is_none() {
            missing.push("qpdf is not installed: written files are not checked for structure");
        }
        if self.pdfium.is_none() {
            missing.push("PDFium is not installed (python3 with pypdfium2): pages are judged by MuPDF alone");
        }
        missing
    }
}

impl Tool {
    /// The command, placed in a `Command`.
    pub(crate) fn command(&self) -> Command {
        Command::new(&self.path)
    }
}

/// The tool at `path` when it runs, with the first line of what it prints
/// for `version_args` as its version, named `name` in front of it.
fn found(path: &Path, version_args: &[&str], numbered: bool) -> Option<Tool> {
    let mut command = Command::new(path);
    command.args(version_args);
    let finished = run_capped(&mut command, query_caps()).ok()?;
    if finished.end != ChildEnd::Exited(true) {
        return None;
    }
    let line = finished.stdout.lines().chain(finished.stderr.lines()).next()?.trim();
    let version = if numbered {
        line.split_whitespace().find(|word| word.starts_with(|c: char| c.is_ascii_digit())).unwrap_or(line)
    } else {
        line
    };
    Some(Tool { path: path.to_path_buf(), version: version.to_owned() })
}

/// The limits a version query runs under.
fn query_caps() -> Caps {
    Caps { memory_mb: 256, timeout: Duration::from_secs(30) }
}
