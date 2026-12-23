//! Drawing helpers shared by the appearance streams this layer writes.

use crate::internal::content::ops::Op;

/// The operator setting `components` as the stroke or fill color: 1 is
/// gray, 3 RGB, 4 CMYK; none for another count.
pub(crate) fn color_op(components: &[f64], stroke: bool) -> Option<Op> {
    Some(match (components, stroke) {
        (&[gray], true) => Op::SetStrokeGray(number(gray)),
        (&[gray], false) => Op::SetFillGray(number(gray)),
        (&[red, green, blue], true) => Op::SetStrokeRgb([red, green, blue].map(number)),
        (&[red, green, blue], false) => Op::SetFillRgb([red, green, blue].map(number)),
        (&[cyan, magenta, yellow, black], true) => Op::SetStrokeCmyk([cyan, magenta, yellow, black].map(number)),
        (&[cyan, magenta, yellow, black], false) => Op::SetFillCmyk([cyan, magenta, yellow, black].map(number)),
        _ => return None,
    })
}

/// A coordinate or color component as content operators take it.
pub(crate) fn number(value: f64) -> f32 {
    #[expect(clippy::cast_possible_truncation, reason = "coordinates on a page fit an f32")]
    let value = value as f32;
    value
}

/// `text` broken into lines no wider than `room`, at its line breaks
/// (`\n`, `\r\n`, or the `\r` Acrobat writes) and between words; a word
/// wider than `room` gets a line of its own.
pub(crate) fn wrap(text: &str, room: f64, width: impl Fn(&str) -> f64) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.replace("\r\n", "\n").split(['\r', '\n']) {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let candidate = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if !line.is_empty() && width(&candidate) > room {
                lines.push(std::mem::replace(&mut line, word.to_owned()));
            } else {
                line = candidate;
            }
        }
        lines.push(line);
    }
    lines
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wrap_breaks_between_words_and_at_each_kind_of_line_break() {
        let width = |text: &str| f64::from(u32::try_from(text.len()).unwrap());
        assert_eq!(wrap("aa bb cc\ndd", 5.0, width), ["aa bb", "cc", "dd"]);
        assert_eq!(wrap("aa\r\nbb\rcc", 5.0, width), ["aa", "bb", "cc"]);
    }
}
