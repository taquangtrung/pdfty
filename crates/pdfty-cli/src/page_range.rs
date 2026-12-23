//! Page ranges as people type them: `1-3,5,8-`, counted from 1.

use anyhow::{Result, bail};

// ========================================================================
// Parsing
// ========================================================================

/// The 0-based page indices that `ranges` selects from a document of
/// `count` pages, in the order given. `N-` runs to the last page and `-N`
/// starts at the first.
pub(crate) fn parse_page_ranges(ranges: &str, count: usize) -> Result<Vec<usize>> {
    let mut indices = Vec::new();
    for part in ranges.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        let (first, last) = if let Some((first, last)) = part.split_once('-') {
            (parse_page(first, 1)?, parse_page(last, count)?)
        } else {
            let page = parse_page(part, 0)?;
            (page, page)
        };
        if first == 0 || last > count || first > last {
            bail!("the range {part} is outside pages 1 to {count}");
        }
        indices.extend(first - 1..last);
    }
    if indices.is_empty() {
        bail!("no pages were selected");
    }
    Ok(indices)
}

/// A page number, or `default` when the text is empty.
fn parse_page(text: &str, default: usize) -> Result<usize> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(default);
    }
    Ok(text.parse()?)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ranges_open_ends_and_order() {
        assert_eq!(parse_page_ranges("3,1-2,9-", 10).unwrap(), [2, 0, 1, 8, 9]);
        assert_eq!(parse_page_ranges("-2", 10).unwrap(), [0, 1]);
    }

    #[test]
    fn test_ranges_outside_the_document_fail() {
        assert!(parse_page_ranges("0", 5).is_err());
        assert!(parse_page_ranges("4-6", 5).is_err());
        assert!(parse_page_ranges("3-2", 5).is_err());
        assert!(parse_page_ranges(",", 5).is_err());
    }
}
