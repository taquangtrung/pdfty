//! The characters of a page in reading order, for finding, selecting and
//! stepping through its text.
//!
//! A [`TextFlow`] reads as [`PageText::plain_text`] does, character for
//! character. A [`TextPosition`] lies between two of its characters, as a
//! caret does, so the text between two positions is what a selection
//! copies. Positions are a page's own: a selection over several pages is a
//! position on its first, one on its last, and all of those between.

use std::ops::Range;

use crate::internal::core::model::Rect;

use crate::internal::content::text::{
    PageText, TextMatch, TextRotation, ends_with_hyphen, is_rtl_char, is_rtl_line, shares_line, union_rect,
};

// ========================================================================
// Constants
// ========================================================================

/// What parts two lines, or two blocks.
const LINE_BREAK: char = '\n';

/// How far apart, as a share of their height, the middles of two boxes on
/// one row may lie.
const ROW_TOLERANCE: f64 = 0.25;

// ========================================================================
// Data Structures
// ========================================================================

/// A page's characters in reading order, with where each one lies. Made by
/// [`PageText::flow`]; keep it while the page is shown, as it takes a pass
/// over the page to make.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextFlow {
    /// The box around each block, and its characters.
    blocks: Vec<(Rect, Range<usize>)>,
    chars: Vec<FlowChar>,
}

/// A place between two characters of a [`TextFlow`], or at either end of
/// it. Positions compare in reading order. One that lies past the end of
/// the flow it is used with counts as its end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextPosition(usize);

/// What a point on a page is nearest to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextHit {
    /// The place before the character nearest to the point: the one to
    /// ask [`TextFlow::range_of`] the word or line of.
    pub character: TextPosition,
    /// Whether the point is on the text: on a character, or between two
    /// words of a line.
    pub is_on_text: bool,
    /// The place nearest to the point, before or after that character: the
    /// one to start or end a selection at.
    pub position: TextPosition,
}

/// A stretch of text to step or select by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextUnit {
    /// One character.
    Character,
    /// A line, without the break after it.
    Line,
    /// A word, as white space parts them.
    Word,
}

/// A character with its place in the flow and its box.
type BoxedChar<'a> = (usize, &'a FlowChar, Rect);

#[derive(Clone, Copy, Debug, PartialEq)]
struct FlowChar {
    /// Its box, a space's being the gap between its words; `None` for a
    /// line break, and for a space with no gap.
    bounds: Option<Rect>,
    ch: char,
    /// Whether it reads from its right edge to its left.
    is_rtl: bool,
    /// The line it is on, counted down the page in reading order.
    line: usize,
    /// Which way its line runs.
    rotation: TextRotation,
}

// ========================================================================
// TextPosition
// ========================================================================

impl TextPosition {
    /// How many characters of the page's [`PageText::plain_text`] lie
    /// before the position.
    #[must_use]
    pub fn offset(self) -> usize {
        self.0
    }
}

// ========================================================================
// PageText
// ========================================================================

impl PageText {
    /// The page's characters in reading order, to select and step through.
    #[must_use]
    pub fn flow(&self) -> TextFlow {
        let mut chars: Vec<FlowChar> = Vec::new();
        let mut blocks = Vec::new();
        let mut line_index = 0;
        for block in &self.blocks {
            let block_start = chars.len();
            let mut pending_hyphen = false;
            for line in &block.lines {
                let Some(first) = line.words.first().and_then(|word| word.text.chars().next()) else { continue };
                let is_line_rtl = is_rtl_line(line);
                let rotation = line.rotation;
                if pending_hyphen && first.is_lowercase() {
                    // The hyphen goes, and the word runs on.
                    chars.pop();
                } else if let Some(last) = chars.last().copied() {
                    chars.push(FlowChar { bounds: None, ch: LINE_BREAK, ..last });
                }
                for word in &line.words {
                    if let Some(last) = chars.last().copied().filter(|last| last.line == line_index)
                        && last.ch != LINE_BREAK
                    {
                        let gap = gap_between(last.bounds, word.char_bounds.first().copied(), rotation);
                        chars.push(FlowChar { bounds: gap, ch: ' ', is_rtl: is_line_rtl, line: line_index, rotation });
                    }
                    let boxes = word.char_bounds.iter().copied().map(Some).chain(std::iter::repeat(None));
                    chars.extend(word.text.chars().zip(boxes).map(|(ch, bounds)| {
                        let is_rtl = is_rtl_char(ch) || is_line_rtl && !ch.is_alphabetic();
                        FlowChar { bounds, ch, is_rtl, line: line_index, rotation }
                    }));
                }
                pending_hyphen = line.words.last().is_some_and(|word| ends_with_hyphen(&word.text));
                line_index += 1;
            }
            let bounds = chars[block_start..].iter().filter_map(|flowed| flowed.bounds).reduce(union_rect);
            blocks.extend(bounds.map(|bounds| (bounds, block_start..chars.len())));
        }
        TextFlow { blocks, chars }
    }
}

// ========================================================================
// TextFlow
// ========================================================================

impl TextFlow {
    // --------------------------------------------------------------------
    // Positions
    // --------------------------------------------------------------------

    /// The position before the first character.
    #[must_use]
    pub fn start(&self) -> TextPosition {
        TextPosition(0)
    }

    /// The position after the last character.
    #[must_use]
    pub fn end(&self) -> TextPosition {
        TextPosition(self.chars.len())
    }

    /// The character at the point (`x`, `y`) of the page, in user space, or
    /// the nearest on the nearest row of the nearest block, so a point
    /// beside a line is nearest to its end; and the position nearest to the
    /// point. `None` on a page without text.
    #[must_use]
    pub fn hit(&self, x: f64, y: f64) -> Option<TextHit> {
        let (index, flowed, bounds) = self.char_at(x, y).or_else(|| self.char_near(x, y))?;
        let turned_x = flowed.rotation.turn([x, y])[0];
        let is_before = (turned_x < middle(flowed.rotation.turn_rect(bounds)).0) != flowed.is_rtl;
        Some(TextHit {
            character: TextPosition(index),
            is_on_text: across(bounds, x) <= 0.0 && along(bounds, y) <= 0.0,
            position: TextPosition(if is_before { index } else { index + 1 }),
        })
    }

    /// The character whose box holds the point; of several, the one whose
    /// middle is nearest.
    fn char_at(&self, x: f64, y: f64) -> Option<BoxedChar<'_>> {
        let off_middle = |bounds: Rect| (x - middle(bounds).0).hypot(y - middle(bounds).1);
        self.boxed_chars(0..self.chars.len())
            .filter(|&(_, _, bounds)| across(bounds, x) <= 0.0 && along(bounds, y) <= 0.0)
            .min_by(|(_, _, a), (_, _, b)| off_middle(*a).total_cmp(&off_middle(*b)))
    }

    /// The character nearest to a point off the text.
    fn char_near(&self, x: f64, y: f64) -> Option<BoxedChar<'_>> {
        // A block beside, above or below the point comes before one off to
        // a corner; of blocks that overlap, the smallest.
        let (_, block) = self.blocks.iter().min_by(|(a, _), (b, _)| {
            let is_off = |bounds: Rect| across(bounds, x) > 0.0 && along(bounds, y) > 0.0;
            let area = |bounds: Rect| (bounds.x1 - bounds.x0) * (bounds.y1 - bounds.y0);
            let distance = |bounds: Rect| across(bounds, x).hypot(along(bounds, y));
            (is_off(*a).cmp(&is_off(*b)))
                .then(distance(*a).total_cmp(&distance(*b)))
                .then(area(*a).total_cmp(&area(*b)))
        })?;
        // From here on in the frame of the block's lines, which run one way.
        let rotation = self.chars[block.start].rotation;
        let [x, y] = rotation.turn([x, y]);
        let turned =
            || self.boxed_chars(block.clone()).map(|(at, flowed, bounds)| (at, flowed, rotation.turn_rect(bounds)));
        let (_, nearest, row) = turned().min_by(|(_, _, a), (_, _, b)| {
            let off_middle = |bounds: Rect| (y - middle(bounds).1).abs();
            along(*a, y).total_cmp(&along(*b, y)).then(off_middle(*a).total_cmp(&off_middle(*b)))
        })?;
        // A row of a table is several lines, one for each column.
        let is_level = |bounds: Rect| (middle(bounds).1 - middle(row).1).abs() < (row.y1 - row.y0) * ROW_TOLERANCE;
        turned()
            .filter(|(_, flowed, bounds)| is_level(*bounds) || flowed.line == nearest.line && shares_line(*bounds, row))
            .min_by(|(_, _, a), (_, _, b)| across(*a, x).total_cmp(&across(*b, x)))
            .map(|(at, flowed, bounds)| (at, flowed, rotation.inverse().turn_rect(bounds)))
    }

    /// The position nearest to `x` across the page on the line `position`
    /// is on: with [`Self::next`] or [`Self::previous`] by a line, a step
    /// down or up the page that keeps its column. On a line that runs up
    /// or down the page, `x` is a place along that: a y.
    #[must_use]
    pub fn position_on_line(&self, position: TextPosition, x: f64) -> TextPosition {
        let Range { start, end } = self.range_of(position, TextUnit::Line);
        let is_sideways = self.chars.get(start.0).is_some_and(|flowed| match flowed.rotation {
            TextRotation::Clockwise | TextRotation::Counterclockwise => true,
            TextRotation::Upright | TextRotation::UpsideDown => false,
        });
        let along_line = |caret: Rect| if is_sideways { caret.y0 } else { caret.x0 };
        let edges = (start.0..=end.0).filter_map(|index| Some((index, along_line(self.caret(TextPosition(index))?))));
        let nearest = edges.min_by(|(_, a), (_, b)| (a - x).abs().total_cmp(&(b - x).abs()));
        nearest.map_or(start, |(index, _)| TextPosition(index))
    }

    /// Where a caret at `position` stands: a box of no width at the edge of
    /// the character after it, or before it at the end of a line; of no
    /// height on a line that runs up or down the page. `None` on a page
    /// without text.
    #[must_use]
    pub fn caret(&self, position: TextPosition) -> Option<Rect> {
        let index = self.clamp(position);
        let edge = |flowed: &FlowChar, is_end: bool| {
            let bounds = flowed.rotation.turn_rect(flowed.bounds?);
            let x = if is_end == flowed.is_rtl { bounds.x0 } else { bounds.x1 };
            Some(flowed.rotation.inverse().turn_rect(Rect { x0: x, x1: x, ..bounds }))
        };
        let after = self.chars.get(index).and_then(|flowed| edge(flowed, false));
        after.or_else(|| edge(self.chars.get(index.checked_sub(1)?)?, true))
    }

    // --------------------------------------------------------------------
    // Selections
    // --------------------------------------------------------------------

    /// The text between two positions, in either order, as
    /// [`PageText::plain_text`] has it.
    #[must_use]
    pub fn text(&self, a: TextPosition, b: TextPosition) -> String {
        self.between(a, b).iter().map(|flowed| flowed.ch).collect()
    }

    /// The boxes to highlight for the text between two positions, in either
    /// order: one for each line it crosses, in user space.
    #[must_use]
    pub fn boxes(&self, a: TextPosition, b: TextPosition) -> Vec<Rect> {
        line_boxes(self.between(a, b))
    }

    // --------------------------------------------------------------------
    // Steps
    // --------------------------------------------------------------------

    /// The `unit` around `position`: that of the character after it, or of
    /// the one before it at the end of a word or line. Empty where there is
    /// none, as between two spaces.
    #[must_use]
    pub fn range_of(&self, position: TextPosition, unit: TextUnit) -> Range<TextPosition> {
        let index = self.clamp(position);
        let parts = |flowed: &FlowChar| match unit {
            TextUnit::Character => false,
            TextUnit::Line => flowed.ch == LINE_BREAK,
            TextUnit::Word => flowed.ch.is_whitespace(),
        };
        if unit == TextUnit::Character {
            let end = (index + 1).min(self.chars.len());
            return TextPosition(end.saturating_sub(1))..TextPosition(end);
        }
        let is_same = |a: &FlowChar, b: &FlowChar| unit != TextUnit::Line || a.line == b.line;
        // The character the unit is around, on one side or the other.
        let inside = |at: usize| self.chars.get(at).filter(|flowed| !parts(flowed)).map(|flowed| (at, flowed));
        let Some((at, around)) = inside(index).or_else(|| inside(index.checked_sub(1)?)) else {
            return TextPosition(index)..TextPosition(index);
        };
        let belongs = |flowed: &&FlowChar| !parts(flowed) && is_same(flowed, around);
        let before = self.chars[..at].iter().rev().take_while(belongs).count();
        let after = self.chars[at..].iter().take_while(belongs).count();
        TextPosition(at - before)..TextPosition(at + after)
    }

    /// The start of the next `unit` after `position`, or the end of the
    /// page.
    #[must_use]
    pub fn next(&self, position: TextPosition, unit: TextUnit) -> TextPosition {
        let index = self.clamp(position);
        if unit == TextUnit::Character {
            return TextPosition((index + 1).min(self.chars.len()));
        }
        let end = self.range_of(position, unit).end.0.max(index);
        let gap = self.chars[end..].iter().take_while(|flowed| flowed.ch.is_whitespace()).count();
        TextPosition(end + gap)
    }

    /// The start of the `unit` that `position` is in, or of the one before
    /// it if `position` is at its start.
    #[must_use]
    pub fn previous(&self, position: TextPosition, unit: TextUnit) -> TextPosition {
        let index = self.clamp(position);
        if unit == TextUnit::Character {
            return TextPosition(index.saturating_sub(1));
        }
        let start = self.range_of(position, unit).start;
        if start.0 < index {
            return start;
        }
        let gap = self.chars[..index].iter().rev().take_while(|flowed| flowed.ch.is_whitespace()).count();
        self.range_of(TextPosition(index - gap), unit).start.min(self.before(index - gap, unit))
    }

    /// The start of the `unit` that ends at `index`.
    fn before(&self, index: usize, unit: TextUnit) -> TextPosition {
        index.checked_sub(1).map_or(self.start(), |last| self.range_of(TextPosition(last), unit).start)
    }

    // --------------------------------------------------------------------
    // Search
    // --------------------------------------------------------------------

    /// As [`PageText::search`].
    pub(super) fn search(&self, query: &str, case_sensitive: bool) -> Vec<TextMatch> {
        let fold = |ch: char, out: &mut Vec<char>| {
            if case_sensitive {
                out.push(ch);
            } else {
                out.extend(ch.to_lowercase());
            }
        };
        let mut needle = Vec::new();
        for word in query.split_whitespace() {
            if !needle.is_empty() {
                needle.push(' ');
            }
            word.chars().for_each(|ch| fold(ch, &mut needle));
        }
        if needle.is_empty() {
            return Vec::new();
        }
        // The folded page, and the character each folded one comes from.
        let count = self.chars.len();
        let (mut folded, mut owners) = (Vec::with_capacity(count), Vec::with_capacity(count));
        for (index, flowed) in self.chars.iter().enumerate() {
            fold(flowed.searched(), &mut folded);
            owners.resize(folded.len(), index);
        }
        let mut matches = Vec::new();
        let mut at = 0;
        while at + needle.len() <= folded.len() {
            if folded[at..at + needle.len()] == needle[..] {
                let found = &self.chars[owners[at]..=owners[at + needle.len() - 1]];
                let text = found.iter().map(FlowChar::searched).collect();
                matches.push(TextMatch { boxes: line_boxes(found), text });
                at += needle.len();
            } else {
                at += 1;
            }
        }
        matches
    }

    // --------------------------------------------------------------------
    // Helpers
    // --------------------------------------------------------------------

    /// The characters of `range` that have a box, with their places.
    fn boxed_chars(&self, range: Range<usize>) -> impl Iterator<Item = BoxedChar<'_>> {
        let start = range.start;
        let chars = self.chars[range].iter().enumerate();
        chars.filter_map(move |(at, flowed)| Some((start + at, flowed, flowed.bounds?)))
    }

    fn clamp(&self, position: TextPosition) -> usize {
        position.0.min(self.chars.len())
    }

    fn between(&self, a: TextPosition, b: TextPosition) -> &[FlowChar] {
        let (a, b) = (self.clamp(a), self.clamp(b));
        &self.chars[a.min(b)..a.max(b)]
    }
}

impl FlowChar {
    /// The character as search reads it: a line break is a space.
    fn searched(&self) -> char {
        if self.ch == LINE_BREAK { ' ' } else { self.ch }
    }
}

/// The union of the boxes of `chars` on each line they cross.
fn line_boxes(chars: &[FlowChar]) -> Vec<Rect> {
    let mut boxes: Vec<Rect> = Vec::new();
    let mut last_line = None;
    for flowed in chars {
        let Some(bounds) = flowed.bounds else { continue };
        match boxes.last_mut() {
            // A word that runs over two lines has boxes on both.
            Some(last)
                if last_line == Some(flowed.line)
                    && shares_line(flowed.rotation.turn_rect(*last), flowed.rotation.turn_rect(bounds)) =>
            {
                *last = union_rect(*last, bounds);
            }
            Some(_) | None => boxes.push(bounds),
        }
        last_line = Some(flowed.line);
    }
    boxes
}

/// The box between two characters beside each other on a line that runs as
/// `rotation` says, if there is one.
fn gap_between(a: Option<Rect>, b: Option<Rect>, rotation: TextRotation) -> Option<Rect> {
    let (a, b) = (rotation.turn_rect(a?), rotation.turn_rect(b?));
    let (x0, x1) = (a.x1.min(b.x1), a.x0.max(b.x0));
    (x0 < x1 && shares_line(a, b)).then(|| rotation.inverse().turn_rect(Rect { x0, x1, ..union_rect(a, b) }))
}

/// How far `x` lies left or right of `bounds`.
fn across(bounds: Rect, x: f64) -> f64 {
    (bounds.x0 - x).max(x - bounds.x1).max(0.0)
}

/// How far `y` lies above or below `bounds`.
fn along(bounds: Rect, y: f64) -> f64 {
    (bounds.y0 - y).max(y - bounds.y1).max(0.0)
}

fn middle(bounds: Rect) -> (f64, f64) {
    (f64::midpoint(bounds.x0, bounds.x1), f64::midpoint(bounds.y0, bounds.y1))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::content::text::{TextBlock, TextLine, TextWord};

    /// A line of words 12 points high, each character 10 wide and each
    /// space 5, from `x` on; right to left if `rtl`.
    fn line(x: f64, baseline: f64, words: &str, rtl: bool) -> TextLine {
        let mut at = x;
        let words: Vec<TextWord> = words
            .split(' ')
            .map(|word| {
                let char_bounds: Vec<Rect> = word
                    .chars()
                    .map(|_| {
                        let (x0, x1) = if rtl { (at - 10.0, at) } else { (at, at + 10.0) };
                        at = if rtl { x0 } else { x1 };
                        Rect { x0, x1, y0: baseline - 2.0, y1: baseline + 10.0 }
                    })
                    .collect();
                at += if rtl { -5.0 } else { 5.0 };
                let bounds = char_bounds.iter().copied().reduce(union_rect).unwrap();
                TextWord { bounds, char_bounds, text: word.to_owned() }
            })
            .collect();
        let bounds = words.iter().map(|word| word.bounds).reduce(union_rect).unwrap();
        TextLine { baseline, bounds, font_size: 12.0, rotation: TextRotation::Upright, words }
    }

    fn page(blocks: Vec<Vec<TextLine>>) -> PageText {
        let block = |lines: Vec<TextLine>| {
            let bounds = lines.iter().map(|line| line.bounds).reduce(union_rect).unwrap();
            TextBlock { bounds, lines }
        };
        PageText { blocks: blocks.into_iter().map(block).collect() }
    }

    /// Two lines whose break splits "example", and a block of its own.
    fn sample() -> PageText {
        page(vec![
            vec![line(0.0, 100.0, "one exam-", false), line(0.0, 80.0, "ple two", false)],
            vec![line(0.0, 20.0, "end", false)],
        ])
    }

    #[test]
    fn test_selected_text_is_a_part_of_the_plain_text() {
        let page = sample();
        let flow = page.flow();
        assert_eq!(flow.text(flow.start(), flow.end()), page.plain_text());
        assert_eq!(page.plain_text(), "one example two\nend");
        let (a, b) = (flow.hit(56.0, 100.0).unwrap().position, flow.hit(39.0, 80.0).unwrap().position);
        // `one ex|am-` to `ple |two`, whichever comes first.
        assert_eq!((flow.text(a, b), flow.text(b, a)), ("ample ".to_owned(), "ample ".to_owned()));
        assert_eq!(flow.boxes(a, b), flow.boxes(b, a));
        let edges: Vec<_> = flow.boxes(a, b).iter().map(|bounds| (bounds.x0, bounds.x1)).collect();
        assert_eq!(edges, [(55.0, 75.0), (0.0, 35.0)]);
    }

    /// `sample` as it lies on a page turned by `rotation`.
    fn turned_sample(rotation: TextRotation) -> PageText {
        let back = rotation.inverse();
        let mut page = sample();
        for block in &mut page.blocks {
            block.bounds = back.turn_rect(block.bounds);
            for line in &mut block.lines {
                line.rotation = rotation;
                for bounds in line.words.iter_mut().flat_map(|word| &mut word.char_bounds) {
                    *bounds = back.turn_rect(*bounds);
                }
            }
        }
        page
    }

    #[test]
    fn test_turned_text_is_selected_as_upright_text_is() {
        let upright = sample().flow();
        for rotation in [TextRotation::Clockwise, TextRotation::Counterclockwise, TextRotation::UpsideDown] {
            let flow = turned_sample(rotation).flow();
            let back = rotation.inverse();
            for [x, y] in [[56.0, 100.0], [39.0, 80.0], [-20.0, 84.0], [300.0, 101.0], [12.0, 60.0]] {
                let [turned_x, turned_y] = back.turn([x, y]);
                assert_eq!(flow.hit(turned_x, turned_y), upright.hit(x, y), "{rotation:?} {x} {y}");
            }
            let boxes = upright.boxes(upright.start(), upright.end());
            let boxes: Vec<Rect> = boxes.into_iter().map(|bounds| back.turn_rect(bounds)).collect();
            assert_eq!(flow.boxes(flow.start(), flow.end()), boxes, "{rotation:?}");
            assert_eq!(flow.caret(flow.end()), upright.caret(upright.end()).map(|caret| back.turn_rect(caret)));
        }
    }

    #[test]
    fn test_hit_takes_the_nearer_side_and_tells_when_off_the_text() {
        let flow = sample().flow();
        let hit = |x, y| {
            let hit = flow.hit(x, y).unwrap();
            (hit.character.offset(), hit.position.offset(), hit.is_on_text)
        };
        assert_eq!(hit(12.0, 100.0), (1, 1, true));
        assert_eq!(hit(18.0, 100.0), (1, 2, true));
        // Between two words of a line.
        assert_eq!(hit(32.0, 100.0), (3, 3, true));
        // Right of a line, and in the space below the first block.
        assert_eq!(hit(500.0, 20.0), (18, 19, false));
        assert_eq!(hit(1.0, 70.0), (8, 8, false));
        // Right of the short second line, level with the end of neither.
        assert_eq!(hit(500.0, 80.0), (14, 15, false));
        assert_eq!(PageText::default().flow().hit(0.0, 0.0), None);
    }

    #[test]
    fn test_hit_beside_a_table_row_is_in_its_nearest_column() {
        // One block, whose rows are a line for each column.
        let row = |y| [line(0.0, y, "ab", false), line(100.0, y, "cd", false)];
        let flow = page(vec![[row(50.0), row(30.0)].concat()]).flow();
        let hit = |x, y| flow.hit(x, y).unwrap().character;
        let nearest = |x, y| flow.text(hit(x, y), flow.next(hit(x, y), TextUnit::Character));
        assert_eq!([nearest(15.0, 30.0), nearest(105.0, 30.0)], ["b", "c"]);
        assert_eq!([nearest(30.0, 30.0), nearest(90.0, 30.0), nearest(200.0, 30.0)], ["b", "c", "d"]);
    }

    #[test]
    fn test_right_to_left_text_selects_from_its_right() {
        let flow = page(vec![vec![line(100.0, 50.0, "אב גד", true)]]).flow();
        // The right half of the rightmost letter is where the line starts.
        assert_eq!(flow.hit(98.0, 50.0).unwrap().position, flow.start());
        assert_eq!(flow.hit(92.0, 50.0).unwrap().position.offset(), 1);
        assert_eq!(flow.caret(flow.start()).unwrap().x0, 100.0);
        assert_eq!(flow.caret(flow.end()).unwrap().x0, 55.0);
    }

    #[test]
    fn test_steps_visit_each_word_and_line_both_ways() {
        let flow = sample().flow();
        let steps = |unit| {
            let mut forward = vec![flow.start()];
            while *forward.last().unwrap() < flow.end() {
                forward.push(flow.next(*forward.last().unwrap(), unit));
            }
            let mut back = vec![flow.end()];
            while *back.last().unwrap() > flow.start() {
                back.push(flow.previous(*back.last().unwrap(), unit));
            }
            back.reverse();
            assert_eq!(forward, back, "{unit:?}");
            forward.windows(2).map(|pair| flow.text(pair[0], pair[1])).collect::<Vec<_>>()
        };
        assert_eq!(steps(TextUnit::Word), ["one ", "example ", "two\n", "end"]);
        assert_eq!(steps(TextUnit::Line), ["one exam", "ple two\n", "end"]);
        assert_eq!(steps(TextUnit::Character).len(), 19);
        let word = flow.range_of(flow.hit(75.0, 100.0).unwrap().position, TextUnit::Word);
        assert_eq!(flow.text(word.start, word.end), "example");
    }

    #[test]
    fn test_step_down_keeps_its_column() {
        let flow = sample().flow();
        let from = flow.hit(36.0, 100.0).unwrap().position;
        let below = flow.position_on_line(flow.next(from, TextUnit::Line), 36.0);
        assert_eq!(flow.text(below, flow.end()), "two\nend");
    }
}
