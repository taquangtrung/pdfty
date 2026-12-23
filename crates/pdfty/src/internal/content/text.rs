//! Text extraction: glyphs to words, lines and blocks in reading order,
//! with ligature expansion, dehyphenation, RTL ordering and match-box search.

use std::cmp::Reverse;
use std::mem;
use std::ops::{ControlFlow, Range};

use crate::internal::core::error::Result;
use crate::internal::core::model::{Page, Rect};
use crate::internal::core::store::Store;

use crate::internal::content::interp::{Device, ShowGlyph, draw_page};
use crate::internal::content::ops::{Point, Transform};

// ========================================================================
// Constants
// ========================================================================

/// The most blocks a page may have and still be read column by column;
/// one with more, which no real page has, is read from the top down.
const MAX_ORDERED_BLOCKS: usize = 1 << 12;

/// Estimated ascent above baseline as a fraction of font size.
const ASCENT_RATIO: f64 = 0.8;
/// Estimated descent below baseline as a fraction of font size.
const DESCENT_RATIO: f64 = 0.2;
/// Minimum glyph width as a fraction of font size when advance is zero.
const MIN_GLYPH_WIDTH_RATIO: f64 = 0.1;
/// Maximum baseline difference (as a fraction of font size) for two glyphs to share a line.
const BASELINE_TOLERANCE: f64 = 0.45;
/// Maximum origin delta (as a fraction of font size) for faux-bold duplicate glyphs.
const FAUX_BOLD_TOLERANCE: f64 = 0.15;
/// Horizontal gap (as a fraction of font size) that starts a new word.
const SPACE_GAP_FACTOR: f64 = 0.22;
/// The same as a fraction of the line's mean glyph width, for narrow fonts,
/// whose spaces are narrow too. The smaller of the two gaps counts.
const SPACE_GAP_PER_GLYPH_WIDTH: f64 = 0.4;
/// How far (as a fraction of font size) a space must reach past the glyph
/// before it to part words: one drawn over that glyph parts nothing.
const SPACE_REACH_MIN: f64 = 0.05;
/// How far a blank's baseline may lie from those of the glyphs beside it
/// for it to part words, as a fraction of its font size.
const BLANK_BASELINE_TOLERANCE: f64 = 0.1;
/// How small the text beside a drop capital is, at most.
const DROP_CAP_TEXT_MAX: f64 = 0.6;
/// How far the text beside a drop capital may start from it, in its own
/// font size.
const DROP_CAP_GAP_MAX: f64 = 1.0;
/// How many bands above the one a drop capital stands on may hold the line
/// it begins.
const DROP_CAP_BAND_REACH: usize = 12;
/// How small a raised or lowered glyph is beside its line's, at most and
/// at least: smaller ones are a text beside a large number or capital.
const SCRIPT_SIZE_MAX: f64 = 0.85;
const SCRIPT_SIZE_MIN: f64 = 0.4;
/// The widest gap (as a fraction of font size) inside a text of raised or
/// lowered glyphs.
const SCRIPT_WORD_GAP_MAX: f64 = 0.6;
/// How far a raised or lowered glyph may lie from its line's nearest, or
/// over it, as a fraction of the line's font size.
const SCRIPT_GAP_MAX: f64 = 0.3;
/// The most characters raised or lowered together. More are a text of
/// their own, as beside a large number.
const SCRIPT_CHARS_MAX: usize = 6;
/// The most glyphs looked at for one that is not blank, so that a file full
/// of spaces takes no longer than another.
const BLANKS_MAX: usize = 8;
/// How many bands above and below may hold the line a raised or lowered
/// glyph belongs to: columns beside it have bands of their own.
const SCRIPT_BAND_REACH: usize = 6;
/// Horizontal gap (as a fraction of font size) that splits a line into separate column segments.
const COLUMN_GAP_FACTOR: f64 = 2.5;
/// Horizontal gap (as a fraction of font size) that splits a line where the
/// lines around it leave the same gutter.
const GUTTER_GAP_FACTOR: f64 = 0.9;
/// How closely (as a fraction of font size) lines start at one place.
const GUTTER_ALIGNMENT: f64 = 0.2;
/// How many bands above and below are asked about a gutter, and how many
/// of them must start a line at its right edge.
const GUTTER_BAND_REACH: usize = 4;
const GUTTER_SUPPORT_MIN: usize = 2;
/// How wide (as a fraction of font size) the text on each side of a gutter
/// is on some of its lines: a list has only its marks on one side, and a
/// table of contents its page numbers.
const GUTTER_TEXT_MIN: f64 = 5.0;
/// Maximum vertical gap (as a fraction of line height) between consecutive lines in one block.
const BLOCK_LINE_GAP: f64 = 1.8;
/// Minimum horizontal overlap fraction for two lines to belong to the same column block.
const COLUMN_OVERLAP_MIN: f64 = 0.05;
/// How much of the lower of two boxes the other must reach beside it for
/// them to be on one line, as a raised or lowered glyph is.
const LINE_OVERLAP_MIN: f64 = 0.25;
/// Soft hyphen code point.
const SOFT_HYPHEN: char = '\u{00AD}';

/// Latin presentation-form ligatures expanded during extraction.
const LIGATURES: [(char, &str); 7] = [
    ('\u{FB00}', "ff"),
    ('\u{FB01}', "fi"),
    ('\u{FB02}', "fl"),
    ('\u{FB03}', "ffi"),
    ('\u{FB04}', "ffl"),
    ('\u{FB05}', "st"),
    ('\u{FB06}', "st"),
];

/// Unicode blocks written right-to-left (Hebrew, Arabic, and Arabic presentation forms).
const RTL_RANGES: [(char, char); 5] = [
    ('\u{0590}', '\u{05FF}'),
    ('\u{0600}', '\u{06FF}'),
    ('\u{0750}', '\u{077F}'),
    ('\u{FB50}', '\u{FDFF}'),
    ('\u{FE70}', '\u{FEFF}'),
];

// ========================================================================
// Data Structures
// ========================================================================

/// Extracted text of one page, structured into blocks, lines and words in reading order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageText {
    /// Text blocks in reading order.
    pub blocks: Vec<TextBlock>,
}

/// A visually contiguous column/paragraph of lines.
#[derive(Clone, Debug, PartialEq)]
pub struct TextBlock {
    /// Bounding box enclosing every line in this block, in user space.
    pub bounds: Rect,
    /// Lines from top to bottom.
    pub lines: Vec<TextLine>,
}

/// One line of words, all running one way.
#[derive(Clone, Debug, PartialEq)]
pub struct TextLine {
    /// Where the baseline lies in user space: its y, or its x where the
    /// line runs up or down the page.
    pub baseline: f64,
    /// Bounding box enclosing every word on this line, in user space.
    pub bounds: Rect,
    /// Dominant font size on this line, in user space.
    pub font_size: f64,
    /// Which way the line runs.
    pub rotation: TextRotation,
    /// Words in reading order.
    pub words: Vec<TextWord>,
}

/// How far a line of text is turned on its page, to the nearest quarter,
/// before the page's own `/Rotate`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextRotation {
    /// A quarter turn right: it runs down the page. Vertical writing does
    /// too, its characters upright.
    Clockwise,
    /// A quarter turn left: it runs up the page.
    Counterclockwise,
    /// Not turned: it runs across the page.
    #[default]
    Upright,
    /// Half a turn.
    UpsideDown,
}

/// One word with its bounding box in user space.
#[derive(Clone, Debug, PartialEq)]
pub struct TextWord {
    /// Tight bounding box of the word's glyphs on its line, in user space.
    pub bounds: Rect,
    /// One box for each character of `text`, in its order, in user space.
    /// Glyphs that give several characters together, such as a ligature or
    /// a run with an `/ActualText`, are split evenly between them. Where
    /// such a run breaks one word over two lines, the boxes of its later
    /// characters lie on the next line.
    pub char_bounds: Vec<Rect>,
    /// Normalized Unicode text of the word.
    pub text: String,
}

/// A search hit on a page, with its matched text and per-line highlight boxes.
#[derive(Clone, Debug, PartialEq)]
pub struct TextMatch {
    /// Highlight rectangles covering the match, one per line crossed.
    pub boxes: Vec<Rect>,
    /// Matched substring from the page text.
    pub text: String,
}

/// A single positioned glyph collected by [`TextDevice`], in the frame of
/// its [`TextRotation`].
#[derive(Clone, Debug)]
struct GlyphBox {
    baseline: f64,
    /// The glyph's box, or that of its run on the run's first line.
    bounds: Rect,
    font_size: f64,
    /// The later lines of a run that `text` stands for as a whole.
    more_lines: Vec<RunLine>,
    /// Where the glyph, or its run's first, starts across the page.
    start_x: f64,
    text: String,
}

/// Where a line may start in a band of glyphs.
#[derive(Clone, Copy, Debug)]
struct LineStart {
    /// Whether wide text ends before it in the band, and wide text follows.
    is_between_texts: bool,
    x: f64,
}

/// A short text of raised or lowered glyphs, and the line it belongs to.
#[derive(Clone, Debug)]
struct Script {
    /// The band of its line.
    band: usize,
    /// Its glyphs in its own band.
    glyphs: Range<usize>,
    /// The glyph of `band` it goes before.
    place: usize,
}

/// The part of a run of glyphs that is on one line.
#[derive(Clone, Copy, Debug)]
struct RunLine {
    baseline: f64,
    bounds: Rect,
    font_size: f64,
}

/// A content-stream [`Device`] that collects only positioned Unicode glyphs.
#[derive(Debug, Default)]
pub struct TextDevice {
    glyphs: Vec<(TextRotation, GlyphBox)>,
    /// Whether the last of `glyphs` is of the run of glyphs being shown.
    is_run_open: bool,
}

// ========================================================================
// Extraction entry points
// ========================================================================

/// Extracts structured text in reading order from `page`.
pub fn extract_page_text(store: &Store, page: &Page) -> Result<PageText> {
    let mut device = TextDevice::default();
    let _ = draw_page(store, page, Transform::IDENTITY, &mut device)?;
    Ok(device.finish())
}

// ========================================================================
// TextDevice
// ========================================================================

impl TextDevice {
    /// Creates an empty text collector.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Groups collected glyphs into words, lines and blocks in reading order.
    /// Text that runs another way than most of the page comes after it.
    #[must_use]
    pub fn finish(self) -> PageText {
        let mut parts =
            [TextRotation::Upright, TextRotation::Clockwise, TextRotation::Counterclockwise, TextRotation::UpsideDown]
                .map(|rotation| (rotation, Vec::new()));
        for (rotation, glyph) in self.glyphs {
            if let Some((_, glyphs)) = parts.iter_mut().find(|(part, _)| *part == rotation) {
                glyphs.extend(glyph.into_lines());
            }
        }
        parts.sort_by_key(|(_, glyphs)| Reverse(glyphs.len()));
        let blocks = parts.into_iter().flat_map(|(rotation, glyphs)| {
            let blocks = build_page_text(glyphs).blocks;
            blocks.into_iter().map(move |block| block.turned(rotation))
        });
        PageText { blocks: blocks.collect() }
    }
}

impl Device for TextDevice {
    fn supports_glyphs(&self) -> bool {
        true
    }

    fn supports_images(&self) -> bool {
        false
    }

    fn supports_masks(&self) -> bool {
        false
    }

    fn supports_outlines(&self) -> bool {
        false
    }

    fn supports_paths(&self) -> bool {
        false
    }

    fn supports_shadings(&self) -> bool {
        false
    }

    fn show_glyph(&mut self, glyph: &ShowGlyph<'_>) -> ControlFlow<()> {
        let was_open = mem::take(&mut self.is_run_open);
        let font_size =
            f64::from(glyph.transform.a.hypot(glyph.transform.b).max(glyph.transform.c.hypot(glyph.transform.d)));
        let is_sized = font_size > 0.0 && font_size.is_finite();
        // A run is laid out as its first glyph is turned.
        let rotation = match self.glyphs.last().filter(|_| glyph.continues_text) {
            Some((rotation, _)) => *rotation,
            None => TextRotation::of(glyph),
        };
        let place = |x, y| rotation.to_frame(glyph.transform.apply(Point { x, y }));
        let (start_x, end_x, baseline) = if let Some(metrics) = glyph.font.vertical_metrics(glyph.code) {
            // It hangs from the pen, centered on the line.
            let left = place(-metrics.origin.x, 0.0)[1];
            (place(0.0, 0.0)[0], place(0.0, metrics.advance)[0], left + font_size * DESCENT_RATIO)
        } else {
            let [start_x, baseline] = rotation.to_frame(glyph.origin);
            (start_x, place(glyph.advance, 0.0)[0], baseline)
        };
        let bounds = Rect {
            x0: start_x.min(end_x),
            x1: start_x.max(end_x),
            y0: baseline - font_size * DESCENT_RATIO,
            y1: baseline + font_size * ASCENT_RATIO,
        };
        if glyph.continues_text {
            self.is_run_open = was_open;
            if let Some((_, run)) = self.glyphs.last_mut().filter(|_| was_open && is_sized) {
                run.extend(RunLine { baseline, bounds, font_size });
            }
            return ControlFlow::Continue(());
        }
        let Some(raw) = glyph.unicode.filter(|raw| is_sized && !raw.is_empty()) else {
            return ControlFlow::Continue(());
        };
        let text = expand_ligatures(raw);
        // Drop faux-bold duplicates painted on top of the previous glyph.
        if let Some((prev_rotation, prev)) = self.glyphs.last()
            && *prev_rotation == rotation
            && prev.text == text
            && (prev.start_x - start_x).abs() <= font_size * FAUX_BOLD_TOLERANCE
            && (prev.baseline - baseline).abs() <= font_size * FAUX_BOLD_TOLERANCE
        {
            return ControlFlow::Continue(());
        }
        let bounds = Rect { x1: bounds.x1.max(bounds.x0 + font_size * MIN_GLYPH_WIDTH_RATIO), ..bounds };
        self.glyphs.push((rotation, GlyphBox { baseline, bounds, font_size, more_lines: Vec::new(), start_x, text }));
        self.is_run_open = true;
        ControlFlow::Continue(())
    }
}

// ========================================================================
// TextRotation
// ========================================================================

impl TextRotation {
    /// The way `glyph` runs. Mirrored text is not turned: files that flip
    /// it, as some hidden text layers are, still lay it out as read.
    fn of(glyph: &ShowGlyph<'_>) -> Self {
        let Transform { a, b, c, d, .. } = glyph.transform;
        let (run_x, run_y) = if glyph.font.is_vertical() { (-c, -d) } else { (a, b) };
        if run_y.abs() > run_x.abs() {
            if run_y > 0.0 { Self::Counterclockwise } else { Self::Clockwise }
        } else if run_x < 0.0 && a * d - b * c > 0.0 {
            Self::UpsideDown
        } else {
            Self::Upright
        }
    }

    /// Where a point of the page lies in the frame turned with the text,
    /// in which lines run from left to right and down.
    fn to_frame(self, point: Point) -> [f64; 2] {
        self.turn([f64::from(point.x), f64::from(point.y)])
    }

    /// `point` of the page as in the frame turned with the text.
    pub(super) fn turn(self, [x, y]: [f64; 2]) -> [f64; 2] {
        match self {
            Self::Clockwise => [-y, x],
            Self::Counterclockwise => [y, -x],
            Self::Upright => [x, y],
            Self::UpsideDown => [-x, -y],
        }
    }

    /// The rotation that undoes this one.
    pub(super) fn inverse(self) -> Self {
        match self {
            Self::Clockwise => Self::Counterclockwise,
            Self::Counterclockwise => Self::Clockwise,
            Self::Upright => Self::Upright,
            Self::UpsideDown => Self::UpsideDown,
        }
    }

    /// `bounds` turned as [`Self::turn`] turns its corners.
    pub(super) fn turn_rect(self, bounds: Rect) -> Rect {
        let ([ax, ay], [bx, by]) = (self.turn([bounds.x0, bounds.y0]), self.turn([bounds.x1, bounds.y1]));
        Rect { x0: ax.min(bx), x1: ax.max(bx), y0: ay.min(by), y1: ay.max(by) }
    }
}

// ========================================================================
// GlyphBox
// ========================================================================

impl GlyphBox {
    /// Takes in the next glyph of the run: on the line the run has come to,
    /// or on a new one if it lies above or below that.
    fn extend(&mut self, glyph: RunLine) {
        let (baseline, bounds, font_size) = match self.more_lines.last_mut() {
            Some(line) => (&mut line.baseline, &mut line.bounds, &mut line.font_size),
            None => (&mut self.baseline, &mut self.bounds, &mut self.font_size),
        };
        if !shares_line(*bounds, glyph.bounds) {
            self.more_lines.push(glyph);
            return;
        }
        *bounds = union_rect(*bounds, glyph.bounds);
        // The largest glyph has the line's baseline, not a raised one.
        if glyph.font_size > *font_size {
            (*baseline, *font_size) = (glyph.baseline, glyph.font_size);
        }
    }

    /// The run as one box a line, its text broken at the spaces nearest to
    /// where the lines' widths put each break. A word that no space breaks
    /// stays whole, on the line it starts on.
    fn into_lines(self) -> Vec<Self> {
        if self.more_lines.is_empty() {
            return vec![self];
        }
        let Self { baseline, bounds, font_size, more_lines, start_x, text } = self;
        let chars: Vec<char> = text.trim().chars().collect();
        let first = RunLine { baseline, bounds, font_size };
        let ends = share_out(chars.len(), &first, &more_lines);
        let mut start = 0;
        let mut pieces =
            vec![Self { baseline, bounds, font_size, more_lines: Vec::new(), start_x, text: String::new() }];
        for (line, end) in more_lines.into_iter().zip(ends) {
            // A break leaves text on both of its sides.
            let spaces = (start + 1..chars.len()).filter(|&at| chars[at].is_whitespace());
            let last = pieces.len() - 1;
            match spaces.min_by_key(|at| at.abs_diff(end)) {
                Some(space) => {
                    pieces[last].text = chars[start..space].iter().collect();
                    start = space + 1;
                    let RunLine { baseline, bounds, font_size } = line;
                    let start_x = bounds.x0;
                    let (more_lines, text) = (Vec::new(), String::new());
                    pieces.push(Self { baseline, bounds, font_size, more_lines, start_x, text });
                }
                None => pieces[last].more_lines.push(line),
            }
        }
        if let Some(last) = pieces.last_mut() {
            last.text = chars[start..].iter().collect();
        }
        pieces
    }

    /// A box for each character of `text`, and whether it is on the first
    /// line of the run. Characters of no direction of their own run as the
    /// line does.
    fn char_boxes(&self, is_line_rtl: bool) -> Vec<(Rect, bool)> {
        let is_rtl = match count_directions(&self.text) {
            (0, 0) => is_line_rtl,
            (rtl, ltr) => rtl > ltr,
        };
        let count = self.text.chars().count();
        let first = RunLine { baseline: self.baseline, bounds: self.bounds, font_size: self.font_size };
        let ends = share_out(count, &first, &self.more_lines).into_iter().chain([count]);
        let lines = std::iter::once(&first).chain(&self.more_lines);
        let mut start = 0;
        let mut boxes = Vec::with_capacity(count);
        for (index, (line, end)) in lines.zip(ends).enumerate() {
            boxes.extend(split_box(line.bounds, end - start, is_rtl).map(|bounds| (bounds, index == 0)));
            start = end;
        }
        boxes
    }
}

/// Where each line of a run ends in its `count` characters, but the last:
/// they are shared out by the lines' widths, at least one to a line while
/// there are enough.
fn share_out(count: usize, first: &RunLine, more_lines: &[RunLine]) -> Vec<usize> {
    let width = |line: &RunLine| line.bounds.x1 - line.bounds.x0;
    let total: f64 = width(first) + more_lines.iter().map(width).sum::<f64>();
    let mut reached = 0.0;
    let mut end = 0;
    let lines = std::iter::once(first).chain(more_lines);
    lines
        .take(more_lines.len())
        .enumerate()
        .map(|(index, line)| {
            reached += width(line);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_precision_loss,
                clippy::cast_sign_loss,
                reason = "a share of the count, which saturates"
            )]
            let share = (reached / total * count as f64).round() as usize;
            let most = count.saturating_sub(more_lines.len() - index);
            end = share.min(most).max((end + 1).min(count));
            end
        })
        .collect()
}

// ========================================================================
// PageText
// ========================================================================

impl PageText {
    /// Plain text in reading order, joining hyphenated words across line breaks.
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for (block_idx, block) in self.blocks.iter().enumerate() {
            if block_idx > 0 && !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&block.plain_text());
        }
        out
    }

    /// Every match of `query` on the page, in reading order, each with one
    /// box a line it crosses. The page reads as [`PageText::plain_text`]
    /// gives it: a word hyphenated across a line break is whole, and words,
    /// lines and blocks are parted by one space, as is any run of white
    /// space in `query`. Unless `case_sensitive`, characters compare by
    /// their lower case. Matches do not overlap.
    #[must_use]
    pub fn search(&self, query: &str, case_sensitive: bool) -> Vec<TextMatch> {
        self.flow().search(query, case_sensitive)
    }
}

// ========================================================================
// TextBlock
// ========================================================================

impl TextBlock {
    /// The block, laid out in the frame of `rotation`, on the page.
    fn turned(mut self, rotation: TextRotation) -> Self {
        if rotation == TextRotation::Upright {
            return self;
        }
        let back = rotation.inverse();
        self.bounds = back.turn_rect(self.bounds);
        for line in &mut self.lines {
            line.rotation = rotation;
            line.bounds = back.turn_rect(line.bounds);
            line.baseline = match rotation {
                TextRotation::Clockwise | TextRotation::Upright => line.baseline,
                TextRotation::Counterclockwise | TextRotation::UpsideDown => -line.baseline,
            };
            for word in &mut line.words {
                word.bounds = back.turn_rect(word.bounds);
                for bounds in &mut word.char_bounds {
                    *bounds = back.turn_rect(*bounds);
                }
            }
        }
        self
    }

    /// Plain text of this block with trailing hyphens joined across line breaks.
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        let mut pending_hyphen = false;
        for line in &self.lines {
            let line_text = line.plain_text();
            if line_text.is_empty() {
                continue;
            }
            if pending_hyphen {
                let starts_lower = line_text.chars().next().is_some_and(char::is_lowercase);
                if starts_lower {
                    out.pop();
                } else {
                    out.push('\n');
                }
            } else if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line_text);
            pending_hyphen = ends_with_hyphen(&line_text);
        }
        out
    }
}

// ========================================================================
// TextLine
// ========================================================================

impl TextLine {
    /// Words of this line joined by single spaces.
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for (idx, word) in self.words.iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            out.push_str(&word.text);
        }
        out
    }
}

// ========================================================================
// Layout and grouping
// ========================================================================

fn build_page_text(mut glyphs: Vec<GlyphBox>) -> PageText {
    if glyphs.is_empty() {
        return PageText::default();
    }
    // Sort top-to-bottom (higher y first in PDF user space), then left-to-right.
    glyphs.sort_by(|a, b| b.baseline.total_cmp(&a.baseline).then_with(|| a.bounds.x0.total_cmp(&b.bounds.x0)));
    // 1. Cluster glyphs into raw baseline bands.
    let mut bands: Vec<Vec<GlyphBox>> = Vec::new();
    for glyph in glyphs {
        let target = bands.iter_mut().find(|band| {
            let ref_glyph = &band[0];
            let tol = ref_glyph.font_size.min(glyph.font_size) * BASELINE_TOLERANCE;
            (ref_glyph.baseline - glyph.baseline).abs() <= tol
        });
        match target {
            Some(band) => band.push(glyph),
            None => bands.push(vec![glyph]),
        }
    }
    for band in &mut bands {
        band.sort_by(|a, b| a.bounds.x0.total_cmp(&b.bounds.x0));
    }
    join_drop_caps(&mut bands);
    join_scripts(&mut bands);
    // 2. Split each band at wide horizontal gaps (column gutters) and build TextLines.
    let starts: Vec<Vec<LineStart>> = bands.iter().map(|band| line_starts(band)).collect();
    let breaks: Vec<Vec<usize>> = (0..bands.len()).map(|index| column_breaks(&bands, &starts, index)).collect();
    let mut lines: Vec<TextLine> = Vec::new();
    for (mut band, breaks) in bands.into_iter().zip(breaks) {
        let last_segments: Vec<Vec<GlyphBox>> = breaks.into_iter().rev().map(|at| band.split_off(at)).collect();
        lines.extend(std::iter::once(band).chain(last_segments.into_iter().rev()).filter_map(build_line));
    }
    // 3. Group lines into blocks (columns/paragraphs).
    let mut blocks = group_lines_into_blocks(lines);
    // 4. Order blocks in reading order: top-to-bottom, left column before right column.
    order_blocks(&mut blocks);
    PageText { blocks }
}

/// Each glyph of `band` that shows something but its first, by its place,
/// with the shown glyph before it.
fn shown_pairs(band: &[GlyphBox]) -> impl Iterator<Item = (usize, &GlyphBox, &GlyphBox)> {
    let shown = || band.iter().enumerate().filter(|(_, glyph)| !is_blank(glyph));
    shown().zip(shown().skip(1)).map(|((_, before), (index, glyph))| (index, before, glyph))
}

/// The gap between two glyphs as a fraction of the larger one's font size.
fn relative_gap(before: &GlyphBox, glyph: &GlyphBox) -> f64 {
    (glyph.bounds.x0 - before.bounds.x1) / before.font_size.max(glyph.font_size)
}

/// Where in `band`, from left to right, a line may start: at its first
/// glyph, and after each gap as wide as a gutter.
fn line_starts(band: &[GlyphBox]) -> Vec<LineStart> {
    let mut starts: Vec<LineStart> = Vec::new();
    let mut is_after_text = false;
    let mut shown = band.iter().filter(|glyph| !is_blank(glyph)).peekable();
    while let Some(first) = shown.next() {
        let mut last = first;
        while let Some(next) = shown.next_if(|next| relative_gap(last, next) <= GUTTER_GAP_FACTOR) {
            last = next;
        }
        let is_text = last.bounds.x1 - first.bounds.x0 >= first.font_size * GUTTER_TEXT_MIN;
        starts.push(LineStart { is_between_texts: is_after_text && is_text, x: first.bounds.x0 });
        is_after_text = is_text;
    }
    starts
}

/// The places in the band at `index` that start another column: after a
/// wide gap, or after a narrower one that is a gutter of the bands around
/// it too.
fn column_breaks(bands: &[Vec<GlyphBox>], starts: &[Vec<LineStart>], index: usize) -> Vec<usize> {
    let near = index.saturating_sub(GUTTER_BAND_REACH)..bands.len().min(index + GUTTER_BAND_REACH + 1);
    let is_gutter = |before: &GlyphBox, glyph: &GlyphBox| {
        let (left, right) = (before.bounds.x1, glyph.bounds.x0);
        let tolerance = glyph.font_size * GUTTER_ALIGNMENT;
        let (mut support, mut between_texts, mut crossings) = (0, 0, 0);
        for other in near.clone() {
            let at = starts[other].partition_point(|start| start.x < right - tolerance);
            if let Some(start) = starts[other].get(at).filter(|start| start.x <= right + tolerance) {
                support += usize::from(other != index);
                between_texts += usize::from(start.is_between_texts);
            } else if crosses(&bands[other], left.midpoint(right)) {
                crossings += 1;
            }
        }
        support.min(between_texts) >= GUTTER_SUPPORT_MIN && support > crossings
    };
    shown_pairs(&bands[index])
        .filter(|(_, before, glyph)| {
            let gap = relative_gap(before, glyph);
            gap > COLUMN_GAP_FACTOR || gap > GUTTER_GAP_FACTOR && is_gutter(before, glyph)
        })
        .map(|(place, _, _)| place)
        .collect()
}

/// Whether the text of `band` runs over `x`: a glyph covers it, or two on
/// its sides are no gutter apart.
fn crosses(band: &[GlyphBox], x: f64) -> bool {
    let place = band.partition_point(|glyph| glyph.bounds.x0 <= x);
    let (before, after) = shown_beside(band, place);
    before.is_some_and(|before| {
        before.bounds.x1 > x || after.is_some_and(|after| relative_gap(before, after) <= GUTTER_GAP_FACTOR)
    })
}

/// Moves each drop capital, which stands on the last of the lines it is as
/// high as, into the first of them, whose text it begins.
fn join_drop_caps(bands: &mut [Vec<GlyphBox>]) {
    for index in 1..bands.len() {
        let Some((at, line, place)) = (0..bands[index].len()).find_map(|at| {
            let (line, place) = drop_cap_line(bands, index, at)?;
            Some((at, line, place))
        }) else {
            continue;
        };
        let mut cap = bands[index].remove(at);
        // It is set as its line is, though its box stays its own.
        let next = &bands[line][place];
        (cap.baseline, cap.font_size) = (next.baseline, next.font_size);
        bands[line].insert(place, cap);
    }
}

/// The band above the one at `index` whose line the glyph `at` begins as a
/// drop capital, and the glyph of that line it goes before.
fn drop_cap_line(bands: &[Vec<GlyphBox>], index: usize, at: usize) -> Option<(usize, usize)> {
    let cap = &bands[index][at];
    let mut chars = cap.text.chars();
    if !(chars.next().is_some_and(char::is_uppercase) && chars.next().is_none()) {
        return None;
    }
    // Whether the capital begins small text, given what it lies between.
    let begins = |(before, after): (Option<&GlyphBox>, Option<&GlyphBox>)| {
        let is_apart = before.is_none_or(|before| cap.bounds.x0 - before.bounds.x1 > cap.font_size);
        is_apart
            && after.is_some_and(|after| {
                after.font_size <= cap.font_size * DROP_CAP_TEXT_MAX
                    && (after.bounds.x0 - cap.bounds.x1).abs() <= after.font_size * DROP_CAP_GAP_MAX
            })
    };
    if !begins((shown_beside(&bands[index], at).0, shown_beside(&bands[index], at + 1).1)) {
        return None;
    }
    (index.saturating_sub(DROP_CAP_BAND_REACH)..index).find_map(|line| {
        let glyphs = &bands[line];
        let place = glyphs.partition_point(|glyph| glyph.bounds.x0 < cap.bounds.x0);
        let (before, after) = shown_beside(glyphs, place);
        let is_level = after.is_some_and(|after| after.baseline < cap.bounds.y1 && after.bounds.y1 > cap.baseline);
        (is_level && begins((before, after))).then_some((line, place))
    })
}

/// Moves raised and lowered glyphs, such as footnote marks, into the band
/// of the line they stand in. Bands run from the top down, each sorted
/// from left to right.
fn join_scripts(bands: &mut Vec<Vec<GlyphBox>>) {
    // Each glyph with its place: a joined one goes before the glyph it was
    // placed at. Moving them all at once costs no more for many than for few.
    let mut placed: Vec<Vec<((usize, bool), GlyphBox)>> = bands.iter().map(|_| Vec::new()).collect();
    let scripts: Vec<Vec<Script>> = (0..bands.len()).map(|index| find_scripts(bands, index)).collect();
    for (index, (band, scripts)) in mem::take(bands).into_iter().zip(scripts).enumerate() {
        let mut scripts = scripts.into_iter().peekable();
        for (at, glyph) in band.into_iter().enumerate() {
            while scripts.next_if(|script| script.glyphs.end <= at).is_some() {}
            match scripts.peek().filter(|script| script.glyphs.contains(&at)) {
                Some(script) => placed[script.band].push(((script.place, false), glyph)),
                None => placed[index].push(((at, true), glyph)),
            }
        }
    }
    bands.extend(placed.into_iter().map(|mut band| {
        band.sort_by_key(|&(place, _)| place);
        band.into_iter().map(|(_, glyph)| glyph).collect::<Vec<_>>()
    }));
}

/// The raised and lowered texts in the band at `index`, from left to right.
fn find_scripts(bands: &[Vec<GlyphBox>], index: usize) -> Vec<Script> {
    let band = &bands[index];
    let mut scripts = Vec::new();
    let mut end = 0;
    while let Some(start) = (end..band.len()).find(|&at| !is_blank(&band[at])) {
        let GlyphBox { mut bounds, mut font_size, ref text, .. } = band[start];
        let mut chars = text.chars().count();
        end = start + 1;
        while let Some(next) = band.get(end) {
            if !is_blank(next) {
                if next.bounds.x0 - bounds.x1 > next.font_size * SCRIPT_WORD_GAP_MAX {
                    break;
                }
                bounds = union_rect(bounds, next.bounds);
                font_size = font_size.max(next.font_size);
                chars += next.text.chars().count();
            }
            end += 1;
        }
        if chars > SCRIPT_CHARS_MAX {
            continue;
        }
        let mut near = index.saturating_sub(SCRIPT_BAND_REACH)..bands.len().min(index + SCRIPT_BAND_REACH + 1);
        scripts.extend(near.find_map(|other| {
            let place = script_place(&bands[other], bounds, font_size).filter(|_| other != index)?;
            Some(Script { band: other, glyphs: start..end, place })
        }));
    }
    scripts
}

/// Where in `band`, sorted from left to right, a run of glyphs in `bounds`
/// stands as raised or lowered: right beside a larger glyph and over none.
fn script_place(band: &[GlyphBox], bounds: Rect, font_size: f64) -> Option<usize> {
    let place = band.partition_point(|glyph| glyph.bounds.x0 < bounds.x0);
    let (before, after) = shown_beside(band, place);
    let is_clear = |glyph: Option<&GlyphBox>, gap: &dyn Fn(Rect) -> f64| {
        glyph.is_none_or(|glyph| gap(glyph.bounds) >= -glyph.font_size * SCRIPT_GAP_MAX)
    };
    let is_beside = |glyph: Option<&GlyphBox>, gap: &dyn Fn(Rect) -> f64| {
        glyph.is_some_and(|glyph| {
            (SCRIPT_SIZE_MIN..=SCRIPT_SIZE_MAX).contains(&(font_size / glyph.font_size))
                && gap(glyph.bounds) <= glyph.font_size * SCRIPT_GAP_MAX
                && shares_line(glyph.bounds, bounds)
        })
    };
    let to_left = |other: Rect| bounds.x0 - other.x1;
    let to_right = |other: Rect| other.x0 - bounds.x1;
    let fits = is_clear(before, &to_left) && is_clear(after, &to_right);
    (fits && (is_beside(before, &to_left) || is_beside(after, &to_right))).then_some(place)
}

/// The nearest glyphs that show something before `place` in `band` and from
/// it on, past a few blank ones.
fn shown_beside(band: &[GlyphBox], place: usize) -> (Option<&GlyphBox>, Option<&GlyphBox>) {
    let before = band[..place].iter().rev().take(BLANKS_MAX).find(|glyph| !is_blank(glyph));
    (before, band[place..].iter().take(BLANKS_MAX).find(|glyph| !is_blank(glyph)))
}

fn is_blank(glyph: &GlyphBox) -> bool {
    glyph.text.chars().all(char::is_whitespace)
}

/// The gap that starts a new word on a line of `glyphs`, sorted from left
/// to right, as a fraction of font size. In a narrow font it is narrower,
/// unless the letters are spaced out.
fn space_gap(glyphs: &[GlyphBox]) -> f64 {
    let shown = glyphs.iter().filter(|glyph| !is_blank(glyph));
    let (count, widths) = shown.fold((0_u32, 0.0), |(count, widths), glyph| {
        #[expect(clippy::cast_precision_loss, reason = "a glyph gives a handful of characters")]
        let chars = glyph.text.chars().count().max(1) as f64;
        (count + 1, widths + (glyph.bounds.x1 - glyph.bounds.x0) / chars / glyph.font_size)
    });
    let mut gaps: Vec<f64> = glyphs
        .windows(2)
        .filter(|pair| !pair.iter().any(is_blank))
        .map(|pair| (pair[1].bounds.x0 - pair[0].bounds.x1) / pair[1].font_size)
        .collect();
    let middle = gaps.len() / 2;
    let spacing = if gaps.is_empty() { 0.0 } else { *gaps.select_nth_unstable_by(middle, f64::total_cmp).1 };
    SPACE_GAP_FACTOR.min(widths / f64::from(count.max(1)) * SPACE_GAP_PER_GLYPH_WIDTH + spacing.max(0.0))
}

/// The line of `glyphs`, which run from left to right.
fn build_line(mut glyphs: Vec<GlyphBox>) -> Option<TextLine> {
    if glyphs.is_empty() {
        return None;
    }
    let space_gap = space_gap(&glyphs);
    let rtl = is_rtl_majority(&glyphs);
    if rtl {
        glyphs.sort_by(|a, b| b.bounds.x1.total_cmp(&a.bounds.x1));
    }
    let font_size = glyphs.iter().map(|g| g.font_size).fold(0.0_f64, f64::max);
    // Raised and lowered glyphs are off the baseline.
    let (count, sum) = glyphs
        .iter()
        .filter(|g| g.font_size > font_size * SCRIPT_SIZE_MAX)
        .fold((0_u32, 0.0), |(count, sum), g| (count + 1, sum + g.baseline));
    let baseline = sum / f64::from(count);
    let mut words: Vec<TextWord> = Vec::new();
    let mut current: Option<TextWord> = None;
    let mut prev_edge: Option<f64> = None;
    for (index, glyph) in glyphs.iter().enumerate() {
        if is_blank(glyph) {
            // One off the baseline of both its neighbors is of other text,
            // that lies across this line's.
            let is_off =
                |shown: &GlyphBox| (glyph.baseline - shown.baseline).abs() > glyph.font_size * BLANK_BASELINE_TOLERANCE;
            if let (Some(before), Some(after)) = shown_beside(&glyphs, index)
                && is_off(before)
                && is_off(after)
            {
                continue;
            }
            let reach = prev_edge.map(|edge| if rtl { edge - glyph.bounds.x0 } else { glyph.bounds.x1 - edge });
            if reach.is_some_and(|reach| reach < glyph.font_size * SPACE_REACH_MIN) {
                continue;
            }
            flush_word(&mut words, &mut current);
            prev_edge = Some(if rtl { glyph.bounds.x0 } else { glyph.bounds.x1 });
            continue;
        }
        if let Some(edge) = prev_edge {
            let gap = if rtl { edge - glyph.bounds.x1 } else { glyph.bounds.x0 - edge };
            if gap > glyph.font_size * space_gap {
                flush_word(&mut words, &mut current);
            }
        }
        for (ch, (bounds, is_on_line)) in glyph.text.chars().zip(glyph.char_boxes(rtl)) {
            if ch.is_whitespace() {
                flush_word(&mut words, &mut current);
                continue;
            }
            let word = current.get_or_insert_with(|| TextWord { bounds, char_bounds: Vec::new(), text: String::new() });
            if is_on_line {
                word.bounds = union_rect(word.bounds, bounds);
            }
            word.text.push(ch);
            word.char_bounds.push(bounds);
        }
        prev_edge = Some(if rtl { glyph.bounds.x0 } else { glyph.bounds.x1 });
    }
    flush_word(&mut words, &mut current);
    let first = words.first()?.bounds;
    let bounds = words.iter().skip(1).fold(first, |acc, word| union_rect(acc, word.bounds));
    Some(TextLine { baseline, bounds, font_size, rotation: TextRotation::Upright, words })
}

fn flush_word(words: &mut Vec<TextWord>, current: &mut Option<TextWord>) {
    words.extend(current.take());
}

/// `bounds` cut across into `count` equal boxes, in reading order: left to
/// right, or right to left on a right-to-left line.
fn split_box(bounds: Rect, count: usize, rtl: bool) -> impl Iterator<Item = Rect> {
    #[expect(clippy::cast_precision_loss, reason = "a glyph gives a handful of characters")]
    let step = (bounds.x1 - bounds.x0) / count.max(1) as f64;
    (0..count).map(move |index| {
        #[expect(clippy::cast_precision_loss, reason = "a glyph gives a handful of characters")]
        let offset = step * index as f64;
        let (x0, x1) = if rtl {
            (bounds.x1 - offset - step, bounds.x1 - offset)
        } else {
            (bounds.x0 + offset, bounds.x0 + offset + step)
        };
        Rect { x0, x1, ..bounds }
    })
}

fn group_lines_into_blocks(mut lines: Vec<TextLine>) -> Vec<TextBlock> {
    lines.sort_by(|a, b| b.baseline.total_cmp(&a.baseline).then_with(|| a.bounds.x0.total_cmp(&b.bounds.x0)));
    let mut blocks: Vec<TextBlock> = Vec::new();
    for line in lines {
        let target = blocks.iter_mut().find(|block| {
            let Some(last) = block.lines.last() else { return false };
            let vertical_gap = last.baseline - line.baseline;
            let max_gap = last.font_size.max(line.font_size) * BLOCK_LINE_GAP;
            vertical_gap >= -last.font_size * BASELINE_TOLERANCE
                && vertical_gap <= max_gap
                && horizontal_overlap(block.bounds, line.bounds) >= COLUMN_OVERLAP_MIN
        });
        match target {
            Some(block) => {
                block.bounds = union_rect(block.bounds, line.bounds);
                block.lines.push(line);
            }
            None => blocks.push(TextBlock { bounds: line.bounds, lines: vec![line] }),
        }
    }
    blocks
}

/// Orders blocks so that side-by-side columns read left-to-right (each column
/// top-to-bottom), while full-width headers/footers stay above/below columns.
///
/// Which of two blocks reads first can run in a circle over three, so no
/// sort can order them: each next block is one that no block left reads
/// before, or the topmost where every one left has such a block.
fn order_blocks(blocks: &mut Vec<TextBlock>) {
    blocks.sort_by(|a, b| b.bounds.y1.total_cmp(&a.bounds.y1).then_with(|| a.bounds.x0.total_cmp(&b.bounds.x0)));
    if blocks.len() > MAX_ORDERED_BLOCKS {
        return;
    }
    let mut left = mem::take(blocks);
    // How many of the blocks left read before each.
    let mut before: Vec<usize> =
        left.iter().map(|block| left.iter().filter(|other| reads_before(other, block)).count()).collect();
    while !left.is_empty() {
        let next = before.iter().position(|&count| count == 0).unwrap_or(0);
        let block = left.remove(next);
        before.remove(next);
        for (other, count) in left.iter().zip(&mut before) {
            if reads_before(&block, other) {
                *count -= 1;
            }
        }
        blocks.push(block);
    }
}

/// Whether `a` reads before `b`: it lies above it, or, where the two share
/// some height, starts to its left.
fn reads_before(a: &TextBlock, b: &TextBlock) -> bool {
    let (a, b) = (a.bounds, b.bounds);
    let higher_first = b.y1.total_cmp(&a.y1);
    if a.y0 >= b.y1 || b.y0 >= a.y1 { higher_first.is_lt() } else { a.x0.total_cmp(&b.x0).then(higher_first).is_lt() }
}

fn horizontal_overlap(a: Rect, b: Rect) -> f64 {
    let overlap = (a.x1.min(b.x1) - a.x0.max(b.x0)).max(0.0);
    let min_width = (a.x1 - a.x0).min(b.x1 - b.x0).max(1.0);
    overlap / min_width
}

pub(super) fn union_rect(a: Rect, b: Rect) -> Rect {
    Rect { x0: a.x0.min(b.x0), x1: a.x1.max(b.x1), y0: a.y0.min(b.y0), y1: a.y1.max(b.y1) }
}

fn expand_ligatures(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if let Some((_, expanded)) = LIGATURES.iter().find(|&&(lig, _)| lig == ch) {
            out.push_str(expanded);
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn is_rtl_char(ch: char) -> bool {
    RTL_RANGES.iter().any(|&(low, high)| (low..=high).contains(&ch))
}

fn is_rtl_majority(glyphs: &[GlyphBox]) -> bool {
    let (rtl, ltr) = glyphs
        .iter()
        .map(|glyph| count_directions(&glyph.text))
        .fold((0, 0), |(rtl, ltr), (more_rtl, more_ltr)| (rtl + more_rtl, ltr + more_ltr));
    rtl > ltr
}

/// Whether most of a line reads right to left.
pub(super) fn is_rtl_line(line: &TextLine) -> bool {
    let (rtl, ltr) = line
        .words
        .iter()
        .map(|word| count_directions(&word.text))
        .fold((0, 0), |(rtl, ltr), (more_rtl, more_ltr)| (rtl + more_rtl, ltr + more_ltr));
    rtl > ltr
}

/// How many characters of `text` are written right to left, and how many
/// letters left to right.
fn count_directions(text: &str) -> (usize, usize) {
    let rtl = text.chars().filter(|&ch| is_rtl_char(ch)).count();
    (rtl, text.chars().filter(|&ch| !is_rtl_char(ch) && ch.is_alphabetic()).count())
}

/// Whether two boxes lie beside each other on a line, not one above the
/// other.
pub(super) fn shares_line(a: Rect, b: Rect) -> bool {
    let overlap = a.y1.min(b.y1) - a.y0.max(b.y0);
    overlap >= (a.y1 - a.y0).min(b.y1 - b.y0) * LINE_OVERLAP_MIN
}

pub(super) fn ends_with_hyphen(line: &str) -> bool {
    let mut chars = line.chars().rev();
    matches!(chars.next(), Some('-' | SOFT_HYPHEN)) && chars.next().is_some_and(char::is_alphabetic)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(text: &str, x: f64, y: f64, width: f64, size: f64) -> GlyphBox {
        GlyphBox {
            baseline: y,
            bounds: Rect { x0: x, x1: x + width, y0: y - size * DESCENT_RATIO, y1: y + size * ASCENT_RATIO },
            font_size: size,
            more_lines: Vec::new(),
            start_x: x,
            text: expand_ligatures(text),
        }
    }

    /// The glyphs of `text` side by side from `x`, each half as wide as the
    /// font size, spaces left as gaps.
    fn glyphs(text: &str, x: f64, y: f64, size: f64) -> Vec<GlyphBox> {
        let step = size / 2.0;
        let places = text.chars().zip((0_u32..).map(|index| x + f64::from(index) * step));
        places.filter(|(ch, _)| *ch != ' ').map(|(ch, x)| glyph(&ch.to_string(), x, y, step, size)).collect()
    }

    #[test]
    fn test_drop_capital_begins_the_first_line_beside_it() {
        let page = [
            glyphs("The heading above", 0.0, 140.0, 10.0),
            vec![glyph("S", 0.0, 100.0, 20.0, 36.0)],
            glyphs("tories are", 20.0, 120.0, 10.0),
            glyphs("powerful", 20.0, 110.0, 10.0),
            glyphs("and so on", 20.0, 100.0, 10.0),
        ];
        let text = build_page_text(page.concat()).plain_text();
        assert!(text.ends_with("Stories are\npowerful\nand so on"), "{text:?}");
    }

    #[test]
    fn test_raised_mark_stays_in_its_line() {
        let page = [
            glyphs("October 18", 0.0, 100.0, 12.0),
            glyphs("th", 60.0, 104.0, 8.0),
            glyphs("feast", 74.0, 100.0, 12.0),
        ];
        let text = build_page_text(page.concat());
        assert_eq!(text.plain_text(), "October 18th feast");
        assert!((text.blocks[0].lines[0].baseline - 100.0).abs() < 1e-9);
    }

    #[test]
    fn test_small_text_beside_a_large_number_is_not_a_mark() {
        let small = [glyphs("years of", 26.0, 114.0, 8.0), glyphs("work done", 26.0, 104.0, 8.0)].concat();
        let text = build_page_text([glyphs("18", 0.0, 100.0, 24.0), small].concat());
        assert!(text.plain_text().contains("years of\nwork done"), "{:?}", text.plain_text());
    }

    #[test]
    fn test_space_drawn_over_a_ligature_parts_no_word() {
        let page = vec![
            glyph("be", 0.0, 0.0, 10.0, 10.0),
            glyph("\u{FB01}", 10.0, 0.0, 6.0, 10.0),
            glyph(" ", 13.0, 0.0, 3.0, 10.0),
            glyph("nden", 16.0, 0.0, 20.0, 10.0),
        ];
        assert_eq!(build_page_text(page).plain_text(), "befinden");
    }

    #[test]
    fn test_space_of_another_line_parts_no_word() {
        let mut page = glyphs("through", 0.0, 0.0, 10.0);
        page.push(glyph(" ", 28.0, 2.0, 3.0, 10.0));
        assert_eq!(build_page_text(page).plain_text(), "through");
    }

    #[test]
    fn test_narrow_font_has_narrow_spaces_and_spaced_letters_have_none() {
        let line = |width: f64, gaps: [f64; 6]| {
            let mut x = 0.0;
            let page = "thefox".chars().zip(gaps).map(|(ch, gap)| {
                x += gap + width;
                glyph(&ch.to_string(), x - width, 0.0, width, 10.0)
            });
            build_page_text(page.collect()).plain_text()
        };
        assert_eq!(line(3.0, [0.0, 0.0, 0.0, 1.8, 0.0, 0.0]), "the fox");
        assert_eq!(line(3.0, [1.5; 6]), "thefox");
    }

    #[test]
    fn test_narrow_gutter_parts_columns_but_not_a_list_from_its_marks() {
        let rows = |left: &str| {
            let row = |y: f64| [glyphs(left, 0.0, y, 10.0), glyphs("the right column", 67.0, y, 10.0)].concat();
            build_page_text([row(100.0), row(88.0), row(76.0)].concat()).blocks.len()
        };
        // Both leave 12 points, less than the gap that parts any line.
        assert_eq!(rows("left column"), 2);
        assert_eq!(rows("         1."), 1);
    }

    #[test]
    fn test_two_column_layout_reads_left_column_before_right_column() {
        let glyphs = vec![
            // Left column (x = 50..130)
            glyph("Left", 50.0, 700.0, 30.0, 12.0),
            glyph("one", 86.0, 700.0, 25.0, 12.0),
            glyph("Left", 50.0, 684.0, 30.0, 12.0),
            glyph("two", 86.0, 684.0, 25.0, 12.0),
            // Right column (x = 300..380)
            glyph("Right", 300.0, 700.0, 35.0, 12.0),
            glyph("one", 342.0, 700.0, 25.0, 12.0),
            glyph("Right", 300.0, 684.0, 35.0, 12.0),
            glyph("two", 342.0, 684.0, 25.0, 12.0),
        ];
        let page = build_page_text(glyphs);
        assert_eq!(page.plain_text(), "Left one\nLeft two\nRight one\nRight two");
    }

    #[test]
    fn test_blocks_that_each_read_before_the_next_in_a_circle_are_ordered() {
        let block = |x0, y0, y1| TextBlock { bounds: Rect { x0, x1: x0 + 10.0, y0, y1 }, lines: Vec::new() };
        // The tall block is left of the high one, which is above the low
        // one, which is left of the tall one: many times over, as a sort
        // that needs a total order panics on more than a few.
        let mut blocks: Vec<TextBlock> = (0..40)
            .flat_map(|step| {
                let y = f64::from(step) * 30.0;
                [block(20.0, y, y + 100.0), block(30.0, y + 60.0, y + 90.0), block(10.0, y + 10.0, y + 40.0)]
            })
            .collect();
        let count = blocks.len();
        order_blocks(&mut blocks);
        assert_eq!(blocks.len(), count);
        // With no circle, the order is the one the pairs give.
        let mut blocks = vec![block(30.0, 0.0, 50.0), block(0.0, 60.0, 70.0), block(10.0, 5.0, 40.0)];
        order_blocks(&mut blocks);
        assert_eq!(blocks.iter().map(|block| block.bounds.x0).collect::<Vec<_>>(), [0.0, 10.0, 30.0]);
    }

    #[test]
    fn test_ligatures_expand_and_trailing_hyphens_join_across_lines() {
        let glyphs = vec![glyph("\u{FB01}re-", 50.0, 700.0, 30.0, 12.0), glyph("place", 50.0, 685.0, 30.0, 12.0)];
        let page = build_page_text(glyphs);
        assert_eq!(page.plain_text(), "fireplace");
    }

    #[test]
    fn test_rtl_line_orders_glyphs_right_to_left() {
        // Visual x positions left-to-right, Hebrew characters read right-to-left: שלום.
        let glyphs = vec![
            glyph("ם", 50.0, 700.0, 8.0, 12.0),
            glyph("ו", 58.0, 700.0, 8.0, 12.0),
            glyph("ל", 66.0, 700.0, 8.0, 12.0),
            glyph("ש", 74.0, 700.0, 8.0, 12.0),
        ];
        let page = build_page_text(glyphs);
        assert_eq!(page.plain_text(), "שלום");
    }

    #[test]
    fn test_search_returns_case_insensitive_matches_with_line_boxes() {
        let glyphs = vec![
            glyph("Hello", 50.0, 700.0, 30.0, 12.0),
            glyph("world", 86.0, 700.0, 30.0, 12.0),
            glyph("again", 50.0, 684.0, 30.0, 12.0),
        ];
        let page = build_page_text(glyphs);
        let hits = page.search("world again", false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "world again");
        assert_eq!(hits[0].boxes.len(), 2);
        assert_eq!(hits[0].boxes[0].x0, 86.0);
        assert_eq!(hits[0].boxes[1].x0, 50.0);
    }

    #[test]
    fn test_search_boxes_only_the_matched_part_of_a_word() {
        // `start` is five glyph widths of 10 from x = 50: `art` is 70..100.
        let page = build_page_text(vec![glyph("start", 50.0, 700.0, 50.0, 12.0)]);
        let hits = page.search("art", true);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].boxes[0].x0, hits[0].boxes[0].x1), (70.0, 100.0));
    }

    #[test]
    fn test_search_finds_a_word_hyphenated_across_lines() {
        let glyphs = vec![glyph("exam-", 50.0, 700.0, 50.0, 12.0), glyph("ple", 50.0, 684.0, 30.0, 12.0)];
        let page = build_page_text(glyphs);
        let hits = page.search("example", false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "example");
        // `exam` without its hyphen, then `ple`.
        assert_eq!(hits[0].boxes.len(), 2);
        assert_eq!(hits[0].boxes[0].x1, 90.0);
    }

    #[test]
    fn test_search_keeps_its_place_where_case_folding_lengthens_text() {
        // `İ` lowers to two characters: the match after it must still be
        // the text it matched.
        let glyphs = vec![glyph("İstanbul", 50.0, 700.0, 80.0, 12.0), glyph("Ankara", 140.0, 700.0, 60.0, 12.0)];
        let page = build_page_text(glyphs);
        let hits = page.search("ankara", false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "Ankara");
        assert_eq!(hits[0].boxes[0].x0, 140.0);
    }

    /// The text extracted from a page drawing `content` with Helvetica as
    /// `/F1`.
    fn helvetica_page_text(content: &'static [u8]) -> PageText {
        use crate::internal::core::limits::Limits;
        use crate::internal::core::model::DIRECT_PAGE;
        use crate::internal::core::syntax::{Dictionary, Name, Object, Stream};
        use bytes::Bytes;

        let mut store = Store::new(Limits::default());
        let font = Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Font"))),
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Type1"))),
            (Name::from(b"BaseFont"), Object::Name(Name::from(b"Helvetica"))),
        ]);
        let font_id = store.insert(Object::Dictionary(font));
        let fonts = Dictionary::from_iter([(Name::from(b"F1"), Object::Reference(font_id))]);
        let resources = Dictionary::from_iter([(Name::from(b"Font"), Object::Dictionary(fonts))]);
        let content_id =
            store.insert(Object::Stream(Stream { data: Bytes::from_static(content), dict: Dictionary::new() }));
        let page = Page {
            dict: Dictionary::from_iter([
                (Name::from(b"Contents"), Object::Reference(content_id)),
                (Name::from(b"MediaBox"), Object::Array([0, 0, 612, 792].map(Object::Integer).to_vec())),
                (Name::from(b"Resources"), Object::Dictionary(resources)),
            ]),
            id: DIRECT_PAGE,
        };
        extract_page_text(&store, &page).unwrap()
    }

    #[test]
    fn test_extract_page_text_reads_content_stream_through_device() {
        let extracted = helvetica_page_text(b"BT /F1 12 Tf 50 700 Td (Hello world) Tj ET");
        assert_eq!(extracted.plain_text(), "Hello world");
        assert_eq!(extracted.search("hello", false).len(), 1);
    }

    #[test]
    fn test_turned_lines_read_as_upright_ones_and_after_them() {
        let page = helvetica_page_text(
            b"BT /F1 12 Tf 0 1 -1 0 300 100 Tm (up one) Tj 0 1 -1 0 314 100 Tm (up two) Tj \
              0 -1 1 0 500 700 Tm (down) Tj 1 0 0 1 50 700 Tm (Most of the page) Tj ET",
        );
        assert_eq!(page.plain_text(), "Most of the page\nup one\nup two\ndown");
        let up = &page.blocks[1].lines[0];
        assert_eq!((up.rotation, up.baseline), (TextRotation::Counterclockwise, 300.0));
        // Its height lies across the page, to the left of its baseline.
        assert!((up.bounds.x0 - 290.4).abs() < 1e-3 && (up.bounds.x1 - 302.4).abs() < 1e-3, "{:?}", up.bounds);
        assert!((up.bounds.y0 - 100.0).abs() < 1e-3 && up.bounds.y1 > 125.0, "{:?}", up.bounds);
    }

    #[test]
    fn test_actual_text_replaces_the_glyphs_it_spans() {
        // The glyphs say "ab" twice; the outer span says "xyz" for the
        // first pair, inner span and all.
        let extracted = helvetica_page_text(
            b"BT /F1 12 Tf 50 700 Td /Span <</ActualText (xyz)>> BDC /Span <</ActualText (q)>> BDC (a) Tj EMC (b) Tj EMC ( ab) Tj ET",
        );
        assert_eq!(extracted.plain_text(), "xyz ab");
    }

    /// The left and right edges of each of the page's words, by its text.
    fn word_spans(page: &PageText) -> Vec<(String, i64, i64)> {
        #[expect(clippy::cast_possible_truncation, reason = "a page's coordinates")]
        let round = |value: f64| value.round() as i64;
        let words = page.blocks.iter().flat_map(|block| &block.lines).flat_map(|line| &line.words);
        words.map(|word| (word.text.clone(), round(word.bounds.x0), round(word.bounds.x1))).collect()
    }

    // Helvetica's `a` and `b` are 0.556 em wide: 5.56 points at size 10.

    #[test]
    fn test_actual_text_covers_every_glyph_of_its_run() {
        // The gap to `c` is a hundredth of a point: one word. Measured from
        // the run's first glyph it would be two.
        let page =
            helvetica_page_text(b"BT /F1 10 Tf 50 700 Td /Span <</ActualText (xyz)>> BDC (abab) Tj EMC (c) Tj ET");
        assert_eq!(word_spans(&page), [("xyzc".to_owned(), 50, 77)]);
        let hits = page.search("yz", true);
        // Two thirds of 22.24 points.
        assert!((hits[0].boxes[0].x0 - 57.41).abs() < 0.01 && (hits[0].boxes[0].x1 - 72.24).abs() < 0.01, "{hits:?}");
    }

    #[test]
    fn test_actual_text_of_several_words_is_several_words() {
        let page = helvetica_page_text(b"BT /F1 10 Tf 50 700 Td /Span <</ActualText (xy z)>> BDC (abab) Tj EMC ET");
        assert_eq!(word_spans(&page), [("xy".to_owned(), 50, 61), ("z".to_owned(), 67, 72)]);
    }

    #[test]
    fn test_actual_text_shown_right_to_left_covers_its_run() {
        // Hebrew alef, bet: each glyph drawn left of the one before.
        let page = helvetica_page_text(
            b"BT /F1 10 Tf /Span <</ActualText <FEFF05D005D1>>> BDC 1 0 0 1 60 700 Tm (a) Tj 1 0 0 1 54.44 700 Tm (b) Tj EMC ET",
        );
        assert_eq!(word_spans(&page), [("\u{5D0}\u{5D1}".to_owned(), 54, 66)]);
        // Alef, read first, is on the right.
        assert_eq!(page.search("\u{5D0}", true)[0].boxes[0].x0.round(), 60.0);
    }

    #[test]
    fn test_actual_text_across_lines_boxes_each_line() {
        // One word broken over two lines reads whole, boxed on both.
        let broken = helvetica_page_text(
            b"BT /F1 10 Tf 50 700 Td /Span <</ActualText (example)>> BDC (abab) Tj -20 -12 Td (aba) Tj EMC ET",
        );
        assert_eq!(broken.plain_text(), "example");
        let hits = broken.search("example", true);
        let edges: Vec<_> = hits[0].boxes.iter().map(|bounds| (bounds.x0.round(), bounds.x1.round())).collect();
        assert_eq!(edges, [(50.0, 72.0), (30.0, 47.0)]);
        // Several words break between two.
        let sentence = helvetica_page_text(
            b"BT /F1 10 Tf 50 700 Td /Span <</ActualText (one two six)>> BDC (ababab) Tj 0 -12 Td (aba) Tj EMC ET",
        );
        assert_eq!(sentence.plain_text(), "one two\nsix");
    }

    #[test]
    fn test_actual_text_with_raised_glyphs_stays_on_its_line() {
        // An exponent, then the line again.
        let page = helvetica_page_text(
            b"BT /F1 10 Tf 50 700 Td /Span <</ActualText (x2y)>> BDC (a) Tj /F1 6 Tf 5 Ts (b) Tj 0 Ts /F1 10 Tf (a) Tj EMC ET",
        );
        assert_eq!(page.search("x2y", true)[0].boxes.len(), 1);
        assert_eq!(word_spans(&page), [("x2y".to_owned(), 50, 64)]);
    }
}
