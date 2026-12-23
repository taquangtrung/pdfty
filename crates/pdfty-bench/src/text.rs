//! The text comparison: each extractor's text of the hand-checked pages of
//! `crates/pdfty-bench/text-truth`, scored for word accuracy and reading order.
//!
//! Phase 3 is done when pdfty beats pdf_oxide and pdftotext here. The
//! crates run in a child under the caps, as in `compare`; pdftotext is an
//! external tool, run under the same caps.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::child::{Caps, ChildEnd, run_capped};
use crate::rivals::Rival;
use crate::truth::{Category, Score, TruthPage, read_manifest, score};

// ========================================================================
// Constants
// ========================================================================

/// The truth set's manifest, under its directory.
const MANIFEST: &str = "pages.tsv";
/// The truth files, under the set's directory.
const PAGES: &str = "pages";
const PDFTOTEXT: &str = "pdftotext";
/// The crates that extract text, in the report's order.
const CRATES: [Rival; 2] = [Rival::Pdfty, Rival::PdfOxide];
/// Every category, in the report's order.
const CATEGORIES: [Category; 7] = [
    Category::Plain,
    Category::Columns,
    Category::Table,
    Category::RightToLeft,
    Category::Cjk,
    Category::Hyphenation,
    Category::Ligatures,
];

// ========================================================================
// Data Structures
// ========================================================================

/// What extracts a page's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Extractor {
    /// A crate, run through `run-one`.
    Crate(Rival),
    /// Poppler's `pdftotext`, in its default reading order mode.
    Pdftotext,
}

/// Where the truth set and its PDFs are, and how to run the extractors.
pub(crate) struct TextSettings<'a> {
    pub(crate) caps: Caps,
    /// The directory the manifest's file paths are under.
    pub(crate) corpora: &'a Path,
    pub(crate) pdftotext: Option<&'a Path>,
    /// The truth set's directory.
    pub(crate) truth: &'a Path,
}

/// One page's scores, one per extractor in [`Extractor::all`]'s order;
/// `None` where the extractor failed.
struct PageScores {
    page: TruthPage,
    scores: Vec<Option<Score>>,
}

// ========================================================================
// Extractor
// ========================================================================

impl Extractor {
    /// Every extractor, in the report's order.
    fn all() -> Vec<Self> {
        CRATES.into_iter().map(Self::Crate).chain([Self::Pdftotext]).collect()
    }

    fn name(self) -> &'static str {
        match self {
            Self::Crate(rival) => rival.name(),
            Self::Pdftotext => PDFTOTEXT,
        }
    }
}

// ========================================================================
// Running
// ========================================================================

/// Scores every extractor on every page of the truth set and returns the
/// report. `extract_with_crate` runs a crate on a file's page, from 0, and
/// gives its text, or `None` when it failed.
pub(crate) fn compare_text(
    settings: &TextSettings<'_>,
    extract_with_crate: impl Fn(Rival, &Path, usize) -> Option<String>,
) -> Result<String> {
    let manifest_path = settings.truth.join(MANIFEST);
    let manifest =
        fs::read_to_string(&manifest_path).with_context(|| format!("cannot read {}", manifest_path.display()))?;
    let pages = read_manifest(&manifest).map_err(|error| anyhow::anyhow!("{}: {error}", manifest_path.display()))?;
    let extractors = Extractor::all();
    let mut results = Vec::with_capacity(pages.len());
    for page in pages {
        let truth_path = settings.truth.join(PAGES).join(format!("{}.txt", page.id));
        let truth = fs::read_to_string(&truth_path).with_context(|| format!("cannot read {}", truth_path.display()))?;
        let file = settings.corpora.join(&page.file);
        check_sha256(&file, &page.sha256)?;
        let index = usize::try_from(page.page.saturating_sub(1))?;
        let scores = extractors
            .iter()
            .map(|&extractor| {
                let text = match extractor {
                    Extractor::Crate(rival) => extract_with_crate(rival, &file, index),
                    Extractor::Pdftotext => pdftotext(settings, &file, page.page),
                };
                text.map(|text| score(&truth, &text))
            })
            .collect();
        results.push(PageScores { page, scores });
    }
    Ok(markdown(&extractors, &results))
}

/// Fails when the file is not the one the truth was checked against.
fn check_sha256(file: &Path, expected: &str) -> Result<()> {
    let data = fs::read(file).with_context(|| format!("cannot read {}", file.display()))?;
    let found: String = Sha256::digest(&data).iter().map(|byte| format!("{byte:02x}")).collect();
    if found != expected {
        bail!("{} has changed since its truth was checked: its SHA-256 is {found}", file.display());
    }
    Ok(())
}

/// pdftotext's text of `page`, from 1, or `None` when it failed.
fn pdftotext(settings: &TextSettings<'_>, file: &Path, page: u32) -> Option<String> {
    let page = page.to_string();
    let mut command = Command::new(settings.pdftotext.map_or_else(|| PathBuf::from(PDFTOTEXT), Path::to_path_buf));
    command.args(["-enc", "UTF-8", "-f", &page, "-l", &page]).arg(file).arg("-");
    let finished = run_capped(&mut command, settings.caps).ok()?;
    matches!(finished.end, ChildEnd::Exited(true)).then_some(finished.stdout)
}

// ========================================================================
// Report
// ========================================================================

/// The report: each extractor's means over every page, then its word
/// accuracy in each category.
fn markdown(extractors: &[Extractor], results: &[PageScores]) -> String {
    let mut out = format!(
        "# Text extraction\n\n{} hand-checked pages of `crates/pdfty-bench/text-truth`. Word accuracy is the harmonic mean of precision and recall over words; reading order is the share of matched words in the truth's order. Each is the mean over pages, and a page an extractor fails on scores 0.\n\n| Extractor | Failed | Precision | Recall | Word accuracy | Reading order |\n|---|---|---|---|---|---|\n",
        results.len()
    );
    for (index, extractor) in extractors.iter().enumerate() {
        let scores: Vec<Option<Score>> = results.iter().map(|result| result.scores[index]).collect();
        let failed = scores.iter().filter(|score| score.is_none()).count();
        let mean = |measure: fn(&Score) -> f64| mean_of(scores.iter().map(|score| score.as_ref().map_or(0.0, measure)));
        let _ = writeln!(
            out,
            "| {} | {failed} | {:.3} | {:.3} | {:.3} | {:.3} |",
            extractor.name(),
            mean(|score| score.precision),
            mean(|score| score.recall),
            mean(Score::f1),
            mean(|score| score.order),
        );
    }
    out.push_str("\n## Word accuracy by category\n\n| Category | Pages |");
    for extractor in extractors {
        let _ = write!(out, " {} |", extractor.name());
    }
    out.push_str("\n|---|---|");
    out.push_str(&"---|".repeat(extractors.len()));
    out.push('\n');
    for category in CATEGORIES {
        let in_category: Vec<&PageScores> =
            results.iter().filter(|result| result.page.categories.contains(&category)).collect();
        if in_category.is_empty() {
            continue;
        }
        let _ = write!(out, "| {category:?} | {} |", in_category.len());
        for index in 0..extractors.len() {
            let accuracy =
                mean_of(in_category.iter().map(|result| result.scores[index].as_ref().map_or(0.0, Score::f1)));
            let _ = write!(out, " {accuracy:.3} |");
        }
        out.push('\n');
    }
    out
}

/// The mean of `values`; 0 when there are none.
fn mean_of(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = values.fold((0.0, 0_u32), |(sum, count), value| (sum + value, count + 1));
    if count == 0 { 0.0 } else { sum / f64::from(count) }
}
