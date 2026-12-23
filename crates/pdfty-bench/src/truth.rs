//! The text ground truth: hand-checked pages with their words in reading
//! order, and the scores extracted text earns against them.
//!
//! The set lives in `crates/pdfty-bench/text-truth`, whose README gives the rules for
//! choosing and checking pages; this module reads its manifest and scores.

use std::collections::HashMap;

use thiserror::Error;

// ========================================================================
// Constants
// ========================================================================

/// The manifest's header line, its columns in order.
pub const MANIFEST_HEADER: &str = "id\tfile\tsha256\tpage\tcategories\tchecked";

/// Starts a comment line in the manifest.
const COMMENT: char = '#';
/// Separates the categories of one page.
const CATEGORY_SEPARATOR: char = ',';
const SHA256_HEX_LEN: usize = 64;

/// The scripts written without spaces between words, so each of their
/// characters counts as a word: CJK symbols and punctuation, kana, the
/// unified ideographs and their extension A, and the full-width forms.
const UNSPACED_SCRIPTS: [(char, char); 5] = [
    ('\u{3000}', '\u{30FF}'),
    ('\u{3400}', '\u{4DBF}'),
    ('\u{4E00}', '\u{9FFF}'),
    ('\u{F900}', '\u{FAFF}'),
    ('\u{FF00}', '\u{FFEF}'),
];

// ========================================================================
// Data Structures
// ========================================================================

/// What makes a page hard to extract, for choosing pages by kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    /// Chinese, Japanese or Korean text.
    Cjk,
    /// Text in two or more columns.
    Columns,
    /// Words broken across lines with a hyphen.
    Hyphenation,
    /// Ligatures, as `fi` drawn as one glyph.
    Ligatures,
    /// One column of plain text.
    Plain,
    /// Right-to-left text, as Arabic or Hebrew.
    RightToLeft,
    /// A table.
    Table,
}

/// Why the manifest cannot be read.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ManifestError {
    /// The first line that is not a comment is not [`MANIFEST_HEADER`].
    #[error("the header is not {MANIFEST_HEADER:?}")]
    Header,
    /// A line is not a page.
    #[error("{0}")]
    Line(BadLine),
}

/// A manifest line that is not a page, in a [`ManifestError`].
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error("line {line} is not a page: {reason}")]
pub struct BadLine {
    /// The line, numbered from 1.
    pub line: usize,
    /// What is wrong with it.
    pub reason: &'static str,
}

/// One hand-checked page: which file and page, and who checked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TruthPage {
    /// What makes the page hard.
    pub categories: Vec<Category>,
    /// Who checked the page, and when.
    pub checked: String,
    /// The file, as a path under `crates/pdfty-bench/corpora`.
    pub file: String,
    /// The name of the page's truth file, `pages/<id>.txt`.
    pub id: String,
    /// The page, numbered from 1 as viewers number it.
    pub page: u32,
    /// The SHA-256 of the file, in hex, so a changed file is noticed.
    pub sha256: String,
}

/// How extracted text compares with a page's truth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Score {
    /// Of the words matched, the share that come in the truth's order:
    /// their longest common subsequence over the words matched.
    pub order: f64,
    /// Of the words extracted, the share the truth has.
    pub precision: f64,
    /// Of the truth's words, the share extracted.
    pub recall: f64,
}

// ========================================================================
// Category
// ========================================================================

impl Category {
    /// The category a manifest names, as `rtl`.
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "cjk" => Self::Cjk,
            "columns" => Self::Columns,
            "hyphenation" => Self::Hyphenation,
            "ligatures" => Self::Ligatures,
            "plain" => Self::Plain,
            "rtl" => Self::RightToLeft,
            "table" => Self::Table,
            _ => return None,
        })
    }
}

// ========================================================================
// Score
// ========================================================================

impl Score {
    /// The harmonic mean of precision and recall: the word accuracy.
    #[must_use]
    pub fn f1(&self) -> f64 {
        let sum = self.precision + self.recall;
        if sum == 0.0 { 0.0 } else { 2.0 * self.precision * self.recall / sum }
    }
}

// ========================================================================
// Reading
// ========================================================================

/// The pages of a manifest: a header, then one tab-separated line a page.
/// Blank lines and lines starting with `#` are skipped.
pub fn read_manifest(text: &str) -> Result<Vec<TruthPage>, ManifestError> {
    let mut lines = text.lines().enumerate().filter(|(_, line)| !line.trim().is_empty() && !line.starts_with(COMMENT));
    if lines.next().map(|(_, line)| line) != Some(MANIFEST_HEADER) {
        return Err(ManifestError::Header);
    }
    lines
        .map(|(index, line)| read_page(line).map_err(|reason| ManifestError::Line(BadLine { line: index + 1, reason })))
        .collect()
}

/// One manifest line.
fn read_page(line: &str) -> Result<TruthPage, &'static str> {
    let fields: Vec<&str> = line.split('\t').collect();
    let [id, file, sha256, page, categories, checked] = fields[..] else { return Err("not six columns") };
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err("the id is not lowercase letters, digits and hyphens");
    }
    if sha256.len() != SHA256_HEX_LEN || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("the sha256 is not 64 hex digits");
    }
    let page = page.parse().ok().filter(|&page| page > 0).ok_or("the page is not a number from 1")?;
    let categories = categories
        .split(CATEGORY_SEPARATOR)
        .map(|name| Category::from_name(name.trim()).ok_or("a category is unknown"))
        .collect::<Result<Vec<_>, _>>()?;
    if file.is_empty() || checked.trim().is_empty() {
        return Err("the file or the checker is missing");
    }
    Ok(TruthPage {
        categories,
        checked: checked.to_owned(),
        file: file.to_owned(),
        id: id.to_owned(),
        page,
        sha256: sha256.to_ascii_lowercase(),
    })
}

// ========================================================================
// Scoring
// ========================================================================

/// The words of `text` in order: runs of characters between spaces, and
/// each character of a script written without spaces on its own.
#[must_use]
pub fn words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    for run in text.split_whitespace() {
        let mut start = 0;
        for (at, character) in run.char_indices() {
            if is_unspaced(character) {
                if start < at {
                    words.push(&run[start..at]);
                }
                let end = at + character.len_utf8();
                words.push(&run[at..end]);
                start = end;
            }
        }
        if start < run.len() {
            words.push(&run[start..]);
        }
    }
    words
}

/// How `extracted` compares with the truth `expected`, word by word.
#[must_use]
pub fn score(expected: &str, extracted: &str) -> Score {
    let expected = words(expected);
    let extracted = words(extracted);
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for word in &expected {
        *counts.entry(word).or_default() += 1;
    }
    let mut matched = 0usize;
    for word in &extracted {
        if let Some(count) = counts.get_mut(word).filter(|count| **count > 0) {
            *count -= 1;
            matched += 1;
        }
    }
    let share = |part: usize, whole: usize| if whole == 0 { 1.0 } else { ratio(part, whole) };
    Score {
        order: share(common_subsequence(&expected, &extracted), matched),
        precision: share(matched, extracted.len()),
        recall: share(matched, expected.len()),
    }
}

/// The length of the longest common subsequence of `a` and `b`.
fn common_subsequence(a: &[&str], b: &[&str]) -> usize {
    let mut row = vec![0usize; b.len() + 1];
    for word in a {
        let mut diagonal = 0;
        for (index, other) in b.iter().enumerate() {
            let above = row[index + 1];
            row[index + 1] = if word == other { diagonal + 1 } else { above.max(row[index]) };
            diagonal = above;
        }
    }
    row[b.len()]
}

/// `part` over `whole`, both counts of words.
#[expect(clippy::cast_precision_loss, reason = "word counts are far below 2^52")]
fn ratio(part: usize, whole: usize) -> f64 {
    part as f64 / whole as f64
}

/// Whether `character` belongs to a script written without spaces.
fn is_unspaced(character: char) -> bool {
    UNSPACED_SCRIPTS.iter().any(|&(first, last)| (first..=last).contains(&character))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::path::Path;

    use super::*;

    #[test]
    fn test_every_page_has_its_truth_and_every_truth_its_page() {
        let truth = Path::new(env!("CARGO_MANIFEST_DIR")).join("text-truth");
        let pages = read_manifest(&fs::read_to_string(truth.join("pages.tsv")).unwrap()).unwrap();
        let mut ids = HashSet::new();
        for page in &pages {
            assert!(ids.insert(page.id.as_str()), "{} is listed twice", page.id);
            let text = fs::read_to_string(truth.join("pages").join(format!("{}.txt", page.id)))
                .unwrap_or_else(|error| panic!("{}: {error}", page.id));
            assert!(!words(&text).is_empty(), "{} has no words", page.id);
        }
        for entry in fs::read_dir(truth.join("pages")).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let Some(id) = name.strip_suffix(".txt") else { continue };
            assert!(ids.contains(id), "pages/{name} is not in pages.tsv");
        }
    }

    #[test]
    fn test_words_split_unspaced_scripts_per_character() {
        assert_eq!(
            words("PDF\u{6587}\u{66F8}\u{3092} read  it"),
            ["PDF", "\u{6587}", "\u{66F8}", "\u{3092}", "read", "it"]
        );
        // Korean puts spaces between words, so a Hangul word stays whole.
        assert_eq!(words("\u{D55C}\u{AE00} \u{BB38}\u{C11C}"), ["\u{D55C}\u{AE00}", "\u{BB38}\u{C11C}"]);
    }

    #[test]
    fn test_score_counts_repeated_words_once_each_and_order_apart() {
        // Every word found, two columns read in the wrong order.
        let swapped = score("a b c d", "c d a b");
        assert_eq!((swapped.precision, swapped.recall, swapped.order), (1.0, 1.0, 0.5));
        // A repeated word extracted three times matches only twice.
        let repeated = score("the the cat", "the the the cat");
        assert_eq!((repeated.precision, repeated.recall), (0.75, 1.0));
        assert!((repeated.f1() - 6.0 / 7.0).abs() < 1e-12);
    }

    #[test]
    fn test_manifest_rejects_a_bad_line_by_its_number() {
        let page = "intro-1\tcommoncrawl/a.pdf\t".to_owned() + &"ab".repeat(32) + "\t3\tcolumns,rtl\tT. T. 2026-12-17";
        let manifest = format!("# comment\n{MANIFEST_HEADER}\n{page}\n");
        let pages = read_manifest(&manifest).unwrap();
        assert_eq!(pages[0].categories, [Category::Columns, Category::RightToLeft]);
        assert_eq!(pages[0].page, 3);
        let bad = format!("{manifest}x\tfile\t00\t1\tplain\tme\n");
        assert_eq!(
            read_manifest(&bad),
            Err(ManifestError::Line(BadLine { line: 4, reason: "the sha256 is not 64 hex digits" }))
        );
        assert_eq!(read_manifest("id\tfile\n"), Err(ManifestError::Header));
    }
}
