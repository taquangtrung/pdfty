//! What the references say about a file: MuPDF's page count, page sizes
//! and drawings, qpdf's structure and its check of written files, and
//! PDFium's drawings.
//!
//! Every reference runs under the same caps as the crates, so a file that
//! makes a reference blow up leaves the run with no reference for that file
//! instead of stopping it.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::child::{Caps, ChildEnd, run_capped};
use crate::pixels::{Bitmap, PixelSize};
use crate::rivals::RENDER_DPI;
use crate::tools::{PDFIUM_DRAW, Tool, Tools};

// ========================================================================
// Constants
// ========================================================================

/// Page sizes closer than this, in points, agree.
const SIZE_TOLERANCE: f64 = 1.0;
/// The trailer's key that marks an encrypted file.
const ENCRYPT_KEY: &str = "/Encrypt";
/// qpdf's exit status when it read the file but found something wrong it
/// could repair, such as a cross-reference table it had to rebuild. The
/// status itself is not kept, so its message decides.
const QPDF_WITH_WARNINGS: &str = "operation succeeded with warnings";
/// The most lines of qpdf's report a record keeps.
const QPDF_REPORT_LINES: usize = 4;
/// The most characters of one line of qpdf's report.
const QPDF_REPORT_LINE: usize = 200;

// ========================================================================
// Data Structures
// ========================================================================

/// A page's size in points, as MuPDF resolves it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Size {
    pub(crate) height: f64,
    pub(crate) width: f64,
}

/// Which reference drew a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Renderer {
    Mupdf,
    Pdfium,
}

/// What MuPDF reports for a file.
#[derive(Clone, Debug, Default)]
pub(crate) struct MupdfInfo {
    /// Whether the file is encrypted; `None` when MuPDF cannot open it.
    pub(crate) encrypted: Option<bool>,
    /// The page count, or `None` if MuPDF cannot open the file or finds no
    /// pages in it, so a damaged file it reads as empty is no reference.
    pub(crate) pages: Option<usize>,
    /// Each sampled page's size, in the order of [`sampled_pages`], `None`
    /// where MuPDF gives none.
    pub(crate) sizes: Vec<Option<Size>>,
}

/// What qpdf reports for a file.
#[derive(Clone, Debug)]
pub(crate) struct QpdfInfo {
    /// Whether `qpdf --check` found nothing wrong.
    pub(crate) clean: bool,
    /// Whether qpdf opens the file, with or without warnings.
    pub(crate) opens: bool,
    /// The page count qpdf reports.
    pub(crate) pages: Option<usize>,
}

/// The references' view of one file.
#[derive(Clone, Debug, Default)]
pub(crate) struct Reference {
    /// The pages each reference drew, as page and renderer.
    pub(crate) drawn: Vec<(usize, Renderer)>,
    pub(crate) mupdf: MupdfInfo,
    /// `None` when qpdf is not installed.
    pub(crate) qpdf: Option<QpdfInfo>,
    /// The file's size in bytes.
    pub(crate) size: u64,
}

/// What `qpdf --check` says about a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Check {
    /// Whether qpdf found nothing wrong.
    pub(crate) clean: bool,
    /// Whether qpdf opened the file at all.
    pub(crate) opens: bool,
    /// What qpdf warned about, kept short.
    pub(crate) report: String,
}

// ========================================================================
// Pages
// ========================================================================

/// Whether two page sizes agree, either as drawn or with the sides
/// swapped by a rotation.
pub(crate) fn sizes_agree(a: Size, b: Size) -> bool {
    let same = close(a.width, b.width) && close(a.height, b.height);
    let swapped = close(a.width, b.height) && close(a.height, b.width);
    same || swapped
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < SIZE_TOLERANCE
}

/// The pages of a `count`-page file the comparison draws: the first, the
/// middle and the last, each once.
pub(crate) fn sampled_pages(count: usize) -> Vec<usize> {
    match count {
        0 => Vec::new(),
        1 | 2 => (0..count).collect(),
        count => vec![0, count / 2, count - 1],
    }
}

// ========================================================================
// Reference
// ========================================================================

impl Reference {
    /// Asks the references about the file, opening it with `password`
    /// (empty for none).
    pub(crate) fn new(file: &Path, password: &str, caps: Caps, tools: &Tools) -> Self {
        let mupdf = &tools.mupdf;
        let info = mupdf_info(file, password, caps, mupdf);
        let pages = info.as_ref().and_then(|info| info.pages);
        let sizes = sampled_pages(pages.unwrap_or(0))
            .into_iter()
            .map(|page| mupdf_size(file, page, password, caps, mupdf))
            .collect();
        let qpdf = tools.qpdf.as_ref().map(|qpdf| {
            let check = qpdf_check(file, password, caps, qpdf);
            QpdfInfo {
                clean: check.as_ref().is_some_and(|check| check.clean),
                opens: check.as_ref().is_some_and(|check| check.opens),
                pages: qpdf_pages(file, password, caps, qpdf),
            }
        });
        Self {
            drawn: Vec::new(),
            mupdf: MupdfInfo { encrypted: mupdf_encrypted(file, password, caps, mupdf), pages, sizes },
            qpdf,
            size: fs::metadata(file).map_or(0, |metadata| metadata.len()),
        }
    }
}

impl MupdfInfo {
    /// What MuPDF says about the first page alone, for the `open` task.
    pub(crate) fn first(&self) -> Option<Size> {
        self.sizes.first().copied().flatten()
    }

    /// MuPDF's size of page `page`, of the sampled ones.
    pub(crate) fn size_of(&self, page: usize) -> Option<Size> {
        let index = sampled_pages(self.pages?).iter().position(|&sampled| sampled == page)?;
        self.sizes.get(index).copied().flatten()
    }
}

/// What `mutool info` says of a file: its page count, `None` when it opens
/// the file to no pages, and whether it is encrypted.
pub(crate) fn mupdf_info(file: &Path, password: &str, caps: Caps, mupdf: &Tool) -> Option<MupdfInfo> {
    let mut command = mupdf.command();
    command.args(["info", "-p", password]).arg(file);
    let finished = run_capped(&mut command, caps).ok()?;
    if finished.end != ChildEnd::Exited(true) {
        return None;
    }
    let line = |prefix: &str| finished.stdout.lines().find_map(|line| line.strip_prefix(prefix).map(str::trim));
    Some(MupdfInfo {
        encrypted: None,
        pages: line("Pages:").and_then(|count| count.parse().ok()).filter(|&count: &usize| count > 0),
        sizes: Vec::new(),
    })
}

/// Whether the file's trailer holds `/Encrypt`, which `mutool show` prints
/// whatever the password; `mutool info` says nothing of encryption.
pub(crate) fn mupdf_encrypted(file: &Path, password: &str, caps: Caps, mupdf: &Tool) -> Option<bool> {
    let mut command = mupdf.command();
    command.args(["show", "-p", password]).arg(file).arg("trailer");
    let finished = run_capped(&mut command, caps).ok()?;
    (finished.end == ChildEnd::Exited(true)).then(|| finished.stdout.contains(ENCRYPT_KEY))
}

/// The page count MuPDF finds, or `None` when it opens the file to no pages.
pub(crate) fn mupdf_pages(file: &Path, password: &str, caps: Caps, mupdf: &Tool) -> Option<usize> {
    mupdf_info(file, password, caps, mupdf).and_then(|info| info.pages)
}

/// The size MuPDF resolves for page `page`, from 0, with inheritance and
/// rotation: `mutool pages` prints only a page's own `/MediaBox`, the text
/// device reports the page as drawn.
pub(crate) fn mupdf_size(file: &Path, page: usize, password: &str, caps: Caps, mupdf: &Tool) -> Option<Size> {
    let mut command = mupdf.command();
    command.args(["draw", "-q", "-F", "stext", "-o", "-", "-p", password]).arg(file).arg(page.to_string());
    let finished = run_capped(&mut command, caps).ok()?;
    if finished.end != ChildEnd::Exited(true) {
        return None;
    }
    let text = finished.stdout;
    let page = &text[text.find("<page ")?..];
    let value = |name: &str| -> Option<f64> {
        let start = page.find(&format!(" {name}=\""))? + name.len() + 3;
        page[start..].split('"').next()?.parse().ok()
    };
    Some(Size { height: value("height")?, width: value("width")? })
}

// ========================================================================
// qpdf
// ========================================================================

/// Runs `qpdf --check` on the file with `password`; `None` when qpdf is not
/// installed or could not finish under the caps.
pub(crate) fn qpdf_check(file: &Path, password: &str, caps: Caps, qpdf: &Tool) -> Option<Check> {
    let mut command = qpdf.command();
    command.args(["--check", &format!("--password={password}")]).arg(file);
    let finished = run_capped(&mut command, caps).ok()?;
    let ChildEnd::Exited(success) = finished.end else {
        return Some(Check { clean: false, opens: false, report: "qpdf did not finish under the caps".to_owned() });
    };
    let text: Vec<&str> = finished.stdout.lines().chain(finished.stderr.lines()).collect();
    let opened = success || text.iter().any(|line| line.contains(QPDF_WITH_WARNINGS) || line.contains("PDF Version"));
    let report = text
        .iter()
        .filter(|line| line.contains("WARNING") || line.contains("ERROR"))
        .take(QPDF_REPORT_LINES)
        .map(|line| line.chars().take(QPDF_REPORT_LINE).collect::<String>())
        .collect::<Vec<_>>()
        .join("; ");
    Some(Check { clean: success, opens: opened, report })
}

/// The page count qpdf reports, from `--show-npages`.
pub(crate) fn qpdf_pages(file: &Path, password: &str, caps: Caps, qpdf: &Tool) -> Option<usize> {
    let mut command = qpdf.command();
    command.args(["--show-npages", &format!("--password={password}")]).arg(file);
    let finished = run_capped(&mut command, caps).ok()?;
    if finished.end != ChildEnd::Exited(true) {
        return None;
    }
    finished.stdout.trim().parse().ok()
}

// ========================================================================
// Renderer
// ========================================================================

impl Renderer {
    /// Draws page `page`, from 0, at [`RENDER_DPI`]; `None` if the reference
    /// cannot draw it under the caps. PDFium draws over `grid`, the pixels
    /// MuPDF drew the page on, and nothing without one; MuPDF needs none.
    pub(crate) fn render(
        self,
        file: &Path,
        page: usize,
        password: &str,
        grid: Option<PixelSize>,
        caps: Caps,
        tools: &Tools,
    ) -> Option<Bitmap> {
        let scratch = std::env::temp_dir().join(format!("pdfty-bench-reference-{}-{}.ppm", std::process::id(), page));
        let bitmap = match self {
            Self::Mupdf => {
                let mut command = tools.mupdf.command();
                command
                    .args(["draw", "-q", "-c", "rgb", "-r", &RENDER_DPI.to_string(), "-p", password, "-o"])
                    .arg(&scratch)
                    .arg(file)
                    .arg((page + 1).to_string());
                drawn(command, &scratch, caps)
            }
            Self::Pdfium => {
                let tool = tools.pdfium.as_ref()?;
                let grid = grid?;
                let mut command = tool.command();
                command.args(["-c", PDFIUM_DRAW]).arg(file).args([
                    page.to_string(),
                    password.to_owned(),
                    scratch.to_string_lossy().into_owned(),
                    grid.width.to_string(),
                    grid.height.to_string(),
                ]);
                drawn(command, &scratch, caps)
            }
        };
        let _ = fs::remove_file(&scratch);
        bitmap
    }
}

/// Runs the drawing command and reads the PPM it writes; `None` when it
/// fails or writes nothing readable.
fn drawn(mut command: Command, output: &Path, caps: Caps) -> Option<Bitmap> {
    let finished = run_capped(&mut command, caps).ok()?;
    (finished.end == ChildEnd::Exited(true))
        .then(|| fs::read(output).ok())
        .flatten()
        .and_then(|data| Bitmap::from_ppm(&data).ok())
}
