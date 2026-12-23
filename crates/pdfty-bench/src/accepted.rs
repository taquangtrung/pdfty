//! The accepted differences: pages known to differ from the references,
//! each with its reason, in a file the harness reads and never hides.
//!
//! A line names a file as the reports name it, then a page from 0 or `*`
//! for every page of it, a bar, and the reason:
//!
//! ```text
//! commoncrawl/0000123.pdf 0 | a scanned page: both references render its halftone, and we do not
//! pdfjs/broken.pdf * | blank in every renderer; the content stream is empty
//! ```
//!
//! Blank lines and lines starting with `#` are ignored. A listed page that
//! matches, or that never ran, is reported as such, so the list stays honest.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

// ========================================================================
// Constants
// ========================================================================

const EVERY_PAGE: &str = "*";
const SEPARATOR: char = '|';

// ========================================================================
// Data Structures
// ========================================================================

/// One accepted difference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Accepted {
    /// The file, relative to the corpus.
    pub(crate) file: PathBuf,
    /// The pages it covers, or `None` for every page.
    pub(crate) pages: Option<Vec<usize>>,
    /// Why the page differs and why that stands.
    pub(crate) reason: String,
}

/// The accepted differences of one run.
#[derive(Clone, Debug, Default)]
pub(crate) struct AcceptedList {
    /// The entries, in the file's order.
    pub(crate) entries: Vec<Accepted>,
    /// Whether the file was there at all; a missing file is an empty list,
    /// which the report says.
    pub(crate) found: bool,
}

// ========================================================================
// AcceptedList
// ========================================================================

impl AcceptedList {
    /// Reads the list at `path`; an empty list when there is no file.
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
        };
        let mut entries = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            entries.push(
                parse(line).with_context(|| format!("{}:{}, an accepted difference", path.display(), index + 1))?,
            );
        }
        Ok(Self { entries, found: true })
    }

    /// The reason a differing page `page` of `file` is accepted, if it is.
    pub(crate) fn reason(&self, file: &Path, page: Option<usize>) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| {
                entry.file == file
                    && entry.pages.as_ref().is_none_or(|pages| page.is_none_or(|page| pages.contains(&page)))
            })
            .map(|entry| entry.reason.as_str())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// One line of the list.
fn parse(line: &str) -> Result<Accepted> {
    let (what, reason) =
        line.split_once(SEPARATOR).ok_or_else(|| anyhow::anyhow!("no '|' between the page and the reason"))?;
    let reason = reason.trim();
    if reason.is_empty() {
        bail!("no reason after '|'");
    }
    let mut words = what.split_whitespace();
    let file = PathBuf::from(words.next().ok_or_else(|| anyhow::anyhow!("no file before '|'"))?);
    let pages = match words.next() {
        None | Some(EVERY_PAGE) => None,
        Some(page) => Some(vec![page.parse().with_context(|| format!("not a page number or '*': {page}"))?]),
    };
    if words.next().is_some() {
        bail!("more than a file and a page before '|'");
    }
    Ok(Accepted { file, pages, reason: reason.to_owned() })
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reason_matches_the_page_or_every_page() {
        let list = AcceptedList {
            entries: vec![
                Accepted { file: PathBuf::from("a.pdf"), pages: Some(vec![2]), reason: "one page".to_owned() },
                Accepted { file: PathBuf::from("b.pdf"), pages: None, reason: "every page".to_owned() },
            ],
            found: true,
        };
        assert_eq!(list.reason(Path::new("a.pdf"), Some(2)), Some("one page"));
        assert_eq!(list.reason(Path::new("a.pdf"), Some(1)), None);
        assert_eq!(list.reason(Path::new("a.pdf"), None), Some("one page"));
        assert_eq!(list.reason(Path::new("b.pdf"), Some(7)), Some("every page"));
        assert_eq!(list.reason(Path::new("c.pdf"), Some(0)), None);
    }

    #[test]
    fn test_a_line_needs_a_reason_and_a_file() {
        let parsed = parse("dir/a.pdf 3 | the halftone differs").unwrap();
        assert_eq!(parsed.file, PathBuf::from("dir/a.pdf"));
        assert_eq!(parsed.pages, Some(vec![3]));
        assert_eq!(parsed.reason, "the halftone differs");
        assert_eq!(parse("a.pdf * | every page").unwrap().pages, None);
        assert!(parse("a.pdf 3 |").is_err());
        assert!(parse("a.pdf 3").is_err());
        assert!(parse("| a reason without a file").is_err());
        assert!(parse("a.pdf 3 4 | two pages in one line").is_err());
    }

    #[test]
    fn test_a_missing_file_is_an_empty_list_and_comments_are_ignored() {
        let missing = AcceptedList::load(Path::new("/nonexistent/accepted.txt")).unwrap();
        assert!(!missing.found && missing.is_empty());
        let path = std::env::temp_dir().join(format!("pdfty-bench-accepted-{}.txt", std::process::id()));
        fs::write(&path, "# a comment\n\na.pdf 0 | why\n").unwrap();
        let list = AcceptedList::load(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(list.found);
        assert_eq!(list.len(), 1);
    }
}
