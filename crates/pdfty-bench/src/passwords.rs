//! The passwords a corpus gives its files, so the comparison opens what its
//! own password does not: hayro's manifests say which password opens which file.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Result, bail};

use crate::child::Caps;
use crate::references::mupdf_pages;
use crate::tools::Tools;

// ========================================================================
// Constants
// ========================================================================

/// The file's name, in a corpus's directory.
pub(crate) const FILE: &str = "passwords.tsv";
/// The file's header line, its two columns.
const HEADER: &str = "file\tpassword";
/// Starts a comment line.
const COMMENT: char = '#';
/// The password of a file that needs none.
const EMPTY: &str = "";

// ========================================================================
// Passwords
// ========================================================================

/// The passwords of the corpus in `dir`, by file as a report names it; no
/// file there means none.
pub(crate) fn read_corpus(dir: &Path) -> Result<HashMap<String, String>> {
    let path = dir.join(FILE);
    if !path.exists() {
        return Ok(HashMap::new());
    }
    parse(&std::fs::read_to_string(&path)?).map_err(|reason| anyhow::anyhow!("{}: {reason}", path.display()))
}

/// The `file<TAB>password` lines after the header; blank lines and lines
/// starting with `#` are skipped.
fn parse(text: &str) -> Result<HashMap<String, String>> {
    let mut lines = text.lines().enumerate().filter(|(_, line)| !line.trim().is_empty() && !line.starts_with(COMMENT));
    if lines.next().map(|(_, line)| line) != Some(HEADER) {
        bail!("the header is not {HEADER:?}");
    }
    lines
        .map(|(index, line)| {
            let (file, password) = line
                .split_once('\t')
                .filter(|(file, _)| !file.is_empty())
                .ok_or_else(|| anyhow::anyhow!("line {} is not a file and a password", index + 1))?;
            Ok((file.to_owned(), password.to_owned()))
        })
        .collect()
}

/// The password the comparison opens `file` with: none when MuPDF opens it
/// with none, else the corpus's password for `name`, then `default`, whoever
/// opens it. MuPDF opens a file whose password is empty whatever it is given,
/// so it only vouches for a password when the empty one fails.
pub(crate) fn opening_password(
    file: &Path,
    name: &str,
    passwords: &HashMap<String, String>,
    default: &str,
    caps: Caps,
    tools: &Tools,
) -> String {
    let opens = |candidate: &str| mupdf_pages(file, candidate, caps, &tools.mupdf).is_some();
    if opens(EMPTY) {
        return EMPTY.to_owned();
    }
    passwords
        .get(name)
        .map(String::as_str)
        .into_iter()
        .chain([default])
        .find(|&candidate| opens(candidate))
        .unwrap_or(default)
        .to_owned()
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_reads_what_follows_the_header_and_names_a_bad_line() {
        let text = "# from hayro's manifests\nfile\tpassword\npdfjs/bug1782186.pdf\tHello\n\npdfium/42270187.pdf\tSyncOP\u{00DC}256PDF\n";
        let passwords = parse(text).unwrap();
        assert_eq!(
            passwords,
            HashMap::from([
                ("pdfjs/bug1782186.pdf".to_owned(), "Hello".to_owned()),
                ("pdfium/42270187.pdf".to_owned(), "SyncOP\u{00DC}256PDF".to_owned()),
            ])
        );
        let bad = "file\tpassword\npdfjs/bug1782186.pdf\tHello\npdfjs/a.pdf\n";
        assert_eq!(parse(bad).unwrap_err().to_string(), "line 3 is not a file and a password");
        assert!(parse("id\tfile\n").unwrap_err().to_string().contains("the header is not"));
    }
}
