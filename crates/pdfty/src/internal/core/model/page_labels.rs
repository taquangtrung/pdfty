//! Page labels: the numbering schemes a viewer shows for pages (ISO 32000-1, 12.4.2).

use crate::internal::core::error::Result;
use crate::internal::core::model::name_tree::{NUMS, tree_pairs};
use crate::internal::core::model::typed::FromObject;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name};

// ========================================================================
// Constants
// ========================================================================

/// Default starting number when `/St` is omitted.
const DEFAULT_START: u32 = 1;

/// Letters in the Latin alphabet, for `A` and `a` numbering styles.
const ALPHABET_LEN: u32 = 26;

/// Roman numeral values and symbols, largest first.
const ROMAN_NUMERALS: [(u32, &str); 13] = [
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
];

// ========================================================================
// Data Structures
// ========================================================================

/// One page label range, starting at `first_page` (zero-based) until the
/// next range or the end of the document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageLabelRange {
    /// Zero-based index of the first page in this range.
    pub first_page: usize,
    /// Optional fixed prefix placed before the formatted number.
    pub prefix: Option<String>,
    /// Starting numeric value for `first_page` (defaults to 1).
    pub start: u32,
    /// Numbering style, or `None` for prefix-only labels.
    pub style: Option<LabelStyle>,
}

/// Numbering style of a page label range (`/S`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelStyle {
    /// Decimal Arabic numerals (`1`, `2`, `3`, ...).
    Decimal,
    /// Lowercase letters (`a`..`z`, `aa`..`zz`, ...).
    LowerAlpha,
    /// Lowercase Roman numerals (`i`, `ii`, `iii`, ...).
    LowerRoman,
    /// Uppercase letters (`A`..`Z`, `AA`..`ZZ`, ...).
    UpperAlpha,
    /// Uppercase Roman numerals (`I`, `II`, `III`, ...).
    UpperRoman,
}

typed_dictionary! {
    /// The catalog's `/PageLabels` number tree root.
    struct CatalogPageLabels {
        page_labels: Option<Dictionary> = b"PageLabels",
    }
}

typed_dictionary! {
    /// A single page label dictionary in `/PageLabels`.
    struct PageLabelDict {
        prefix: Option<String> = b"P",
        start: Option<i64> = b"St",
        style: Option<Name> = b"S",
    }
}

// ========================================================================
// LabelStyle
// ========================================================================

impl LabelStyle {
    fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"D" => Some(Self::Decimal),
            b"R" => Some(Self::UpperRoman),
            b"r" => Some(Self::LowerRoman),
            b"A" => Some(Self::UpperAlpha),
            b"a" => Some(Self::LowerAlpha),
            _ => None,
        }
    }

    /// Formats a positive page number `n` in this style.
    #[must_use]
    pub fn format(self, n: u32) -> String {
        match self {
            Self::Decimal => n.to_string(),
            Self::UpperRoman => format_roman(n),
            Self::LowerRoman => format_roman(n).to_ascii_lowercase(),
            Self::UpperAlpha => format_alpha(n, b'A'),
            Self::LowerAlpha => format_alpha(n, b'a'),
        }
    }
}

// ========================================================================
// PageLabelRange
// ========================================================================

impl PageLabelRange {
    /// Formats the label for zero-based `page_index` within this range.
    #[must_use]
    pub fn format_page(&self, page_index: usize) -> String {
        let mut out = self.prefix.clone().unwrap_or_default();
        if let Some(style) = self.style {
            let offset = u32::try_from(page_index.saturating_sub(self.first_page)).unwrap_or(u32::MAX);
            let number = self.start.saturating_add(offset);
            out.push_str(&style.format(number));
        }
        out
    }
}

// ========================================================================
// Reading
// ========================================================================

/// The document's `/PageLabels` ranges, sorted by `first_page`.
///
/// Returns an empty list if the catalog has no `/PageLabels` tree.
pub fn page_label_ranges(store: &Store) -> Result<Vec<PageLabelRange>> {
    let catalog = store.catalog()?;
    let Some(root) = CatalogPageLabels::read(store, catalog.as_dict()?)?.page_labels else {
        return Ok(Vec::new());
    };
    let mut ranges = Vec::new();
    for [key, value] in tree_pairs(store, &root, NUMS)? {
        let Some(first_page) = i64::from_object(store, &key)?.and_then(|n| usize::try_from(n).ok()) else { continue };
        let Some(label_dict) = Dictionary::from_object(store, &value)? else { continue };
        let entry = PageLabelDict::read(store, &label_dict)?;
        let start = entry.start.and_then(|n| u32::try_from(n).ok()).filter(|&n| n >= 1).unwrap_or(DEFAULT_START);
        let style = entry.style.as_ref().and_then(|name| LabelStyle::from_name(name.as_bytes()));
        ranges.push(PageLabelRange { first_page, prefix: entry.prefix, start, style });
    }
    ranges.sort_by_key(|range| range.first_page);
    Ok(ranges)
}

/// The formatted label of zero-based page `index`, or its 1-based decimal
/// number if no `/PageLabels` range covers it.
pub fn page_label(store: &Store, index: usize) -> Result<String> {
    let ranges = page_label_ranges(store)?;
    Ok(format_page_label(&ranges, index))
}

/// Formats the label of zero-based page `index` from sorted `ranges`,
/// falling back to 1-based decimal when no range covers `index`.
#[must_use]
pub fn format_page_label(ranges: &[PageLabelRange], index: usize) -> String {
    let pos = ranges.partition_point(|range| range.first_page <= index);
    match pos.checked_sub(1).and_then(|i| ranges.get(i)) {
        Some(range) => range.format_page(index),
        None => (index + 1).to_string(),
    }
}

fn format_roman(mut n: u32) -> String {
    let mut out = String::new();
    for &(value, symbol) in &ROMAN_NUMERALS {
        while n >= value {
            out.push_str(symbol);
            n -= value;
        }
    }
    out
}

/// PDF letter numbering: 1..=26 -> A..=Z, 27..=52 -> AA..=ZZ, etc.
fn format_alpha(n: u32, base: u8) -> String {
    let zero_based = n.saturating_sub(1);
    let repeat = (zero_based / ALPHABET_LEN + 1) as usize;
    let letter = (base + (zero_based % ALPHABET_LEN) as u8) as char;
    std::iter::repeat_n(letter, repeat).collect()
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_roman_and_alpha_page_label_formatting() {
        assert_eq!(LabelStyle::LowerRoman.format(1), "i");
        assert_eq!(LabelStyle::LowerRoman.format(4), "iv");
        assert_eq!(LabelStyle::UpperRoman.format(1999), "MCMXCIX");
        assert_eq!(LabelStyle::UpperAlpha.format(1), "A");
        assert_eq!(LabelStyle::UpperAlpha.format(26), "Z");
        assert_eq!(LabelStyle::UpperAlpha.format(27), "AA");
        assert_eq!(LabelStyle::LowerAlpha.format(53), "aaa");
    }

    #[test]
    fn test_format_page_label_selects_range_and_applies_prefix_and_start() {
        let ranges = vec![
            PageLabelRange { first_page: 0, prefix: None, start: 1, style: Some(LabelStyle::LowerRoman) },
            PageLabelRange { first_page: 4, prefix: None, start: 1, style: Some(LabelStyle::Decimal) },
            PageLabelRange { first_page: 7, prefix: Some("A-".to_owned()), start: 8, style: Some(LabelStyle::Decimal) },
            PageLabelRange { first_page: 9, prefix: Some("Cover".to_owned()), start: 1, style: None },
        ];
        assert_eq!(format_page_label(&ranges, 0), "i");
        assert_eq!(format_page_label(&ranges, 3), "iv");
        assert_eq!(format_page_label(&ranges, 4), "1");
        assert_eq!(format_page_label(&ranges, 6), "3");
        assert_eq!(format_page_label(&ranges, 7), "A-8");
        assert_eq!(format_page_label(&ranges, 8), "A-9");
        assert_eq!(format_page_label(&ranges, 9), "Cover");
    }
}
