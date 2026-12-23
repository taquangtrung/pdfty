//! The text operators: text state, positioning, and showing glyphs.

use std::sync::Arc;

use crate::internal::core::error::Result;
use crate::internal::core::syntax::PdfString;

use crate::internal::content::font::{Code, Font, Type3Glyph};
use crate::internal::content::interp::{
    ClipPath, Device, FillPath, FillRule, Interpreter, Path, ShowGlyph, StrokePath,
};
use crate::internal::content::ops::{FontSelection, Point, SpacedText, TextPiece, Transform};

// ========================================================================
// Constants
// ========================================================================

/// `TJ` adjustments are thousandths of the font size.
const ADJUSTMENT_SCALE: f32 = 0.001;

/// Word spacing applies to the single-byte code 32 alone.
const SPACE: Code = Code { len: 1, value: 32 };

/// The text rendering modes that add the glyphs to the clip.
const FIRST_CLIP_MODE: i32 = 4;

/// The largest glyph, in device pixels to the em, whose origin moves
/// onto the subpixel grid; larger ones are filled as paths.
const MAX_GRID_GLYPH_SIZE: f32 = 256.0;

/// From each size up, in pixels to the em, a glyph's origin moves along
/// the text in steps of the matching pixel fraction: quarter pixels for
/// small glyphs, whole ones for large.
const ALONG_STEPS: [(f32, f32); 3] = [(48.0, 1.0), (24.0, 0.5), (0.0, 0.25)];

/// The same across the text, where smaller glyphs already snap to whole
/// pixels.
const ACROSS_STEPS: [(f32, f32); 3] = [(8.0, 1.0), (4.0, 0.5), (0.0, 0.25)];

// ========================================================================
// Data Structures
// ========================================================================

/// The text parameters of the graphics state.
#[derive(Clone, Debug)]
pub(super) struct TextState {
    pub(super) char_spacing: f32,
    pub(super) font: Option<Arc<Font>>,
    /// `Tz` as a fraction: 1 draws glyphs at their own width.
    pub(super) horizontal_scaling: f32,
    pub(super) leading: f32,
    pub(super) mode: i32,
    pub(super) rise: f32,
    pub(super) size: f32,
    pub(super) word_spacing: f32,
}

/// Which paint of the text rendering mode a Type 3 glyph's procedure
/// runs for; a `d1` glyph paints its shape in that paint alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Type3Pass {
    Fill,
    /// Invisible text, where only a `d0` glyph's own colors show.
    Hidden,
    Stroke,
}

/// What a text rendering mode does with each glyph.
#[derive(Clone, Copy, Debug)]
struct GlyphPainting {
    clip: bool,
    fill: bool,
    stroke: bool,
}

// ========================================================================
// TextState
// ========================================================================

impl Default for TextState {
    fn default() -> Self {
        Self {
            char_spacing: 0.0,
            font: None,
            horizontal_scaling: 1.0,
            leading: 0.0,
            mode: 0,
            rise: 0.0,
            size: 0.0,
            word_spacing: 0.0,
        }
    }
}

// ========================================================================
// GlyphPainting
// ========================================================================

impl GlyphPainting {
    /// The painting of a `Tr` mode; an unknown mode fills, as mode 0 does.
    fn from_mode(mode: i32) -> Self {
        let (fill, stroke) = match mode.rem_euclid(FIRST_CLIP_MODE) {
            1 => (false, true),
            2 => (true, true),
            3 => (false, false),
            _ => (true, false),
        };
        let clip = (FIRST_CLIP_MODE..=7).contains(&mode);
        // Mode 7 is clip only, which `rem_euclid` reads as mode 3.
        Self { clip, fill, stroke }
    }
}

// ========================================================================
// Interpreter
// ========================================================================

impl<D: Device> Interpreter<'_, D> {
    /// `BT`: the text and line matrices start over.
    pub(super) fn begin_text(&mut self) {
        self.text_matrix = Transform::IDENTITY;
        self.line_matrix = Transform::IDENTITY;
    }

    /// `Tf`.
    pub(super) fn set_font(&mut self, selection: &FontSelection) -> Result<()> {
        self.state.text.size = selection.size;
        self.state.text.font = self.load_font(selection.name.as_bytes())?;
        Ok(())
    }

    /// `TD`: moves to the next line and sets the leading to match.
    pub(super) fn move_text_set_leading(&mut self, offset: Point) {
        self.state.text.leading = -offset.y;
        self.move_text(offset);
    }

    /// `Tm`.
    pub(super) fn set_text_matrix(&mut self, matrix: Transform) {
        self.text_matrix = matrix;
        self.line_matrix = matrix;
    }

    /// `TJ`: text pieces with adjustments between them.
    pub(super) fn show_adjusted(&mut self, pieces: &[TextPiece]) -> Result<()> {
        for piece in pieces {
            match piece {
                TextPiece::Adjustment(adjustment) => {
                    let text = &self.state.text;
                    let shift = -adjustment * ADJUSTMENT_SCALE * text.size;
                    if text.font.as_ref().is_some_and(|font| font.is_vertical()) {
                        self.advance_vertical(shift);
                    } else {
                        self.advance(shift * text.horizontal_scaling);
                    }
                }
                TextPiece::Text(string) => self.show_text(string)?,
            }
        }
        Ok(())
    }

    /// `'` and `"`: the next line, then the text.
    pub(super) fn next_line_show_text(&mut self, string: &PdfString) -> Result<()> {
        self.next_line();
        self.show_text(string)
    }

    /// `"`: sets word and character spacing, then shows text on the next line.
    pub(super) fn next_line_show_spaced(&mut self, spaced: &SpacedText) -> Result<()> {
        self.state.text.word_spacing = spaced.word_spacing;
        self.state.text.char_spacing = spaced.char_spacing;
        self.next_line_show_text(&spaced.text)
    }

    /// The font named `name` in the resources, loaded once per object.
    fn load_font(&mut self, name: &[u8]) -> Result<Option<Arc<Font>>> {
        let Some(entry) = self.resource_entry(b"Font", name)? else {
            self.warn(format!("no font /{}", String::from_utf8_lossy(name)))?;
            return Ok(None);
        };
        let id = entry.as_reference();
        if let Some(font) = id.and_then(|id| self.fonts.get(&id)) {
            return Ok(Some(Arc::clone(font)));
        }
        let object = self.store.resolve(&entry)?;
        self.check_decoded()?;
        let load = || Font::load(self.store, object.as_dict()?);
        let font = match id {
            Some(id) => {
                self.store.derived_within(id, self.store.limits().max_cached_font_bytes, Font::kept_bytes, load)?
            }
            None => Arc::new(load()?),
        };
        // A page pays for each of its fonts once, as it does for its
        // images, whether or not another page read it before: what a page
        // may use does not depend on the pages drawn before it.
        self.account_decoded(font.decoded_bytes())?;
        if let Some(id) = id {
            self.fonts.insert(id, Arc::clone(&font));
        }
        Ok(Some(font))
    }

    /// `Td`.
    pub(super) fn move_text(&mut self, offset: Point) {
        self.line_matrix = Transform { e: offset.x, f: offset.y, ..Transform::IDENTITY }.then(self.line_matrix);
        self.text_matrix = self.line_matrix;
    }

    /// `T*`.
    pub(super) fn next_line(&mut self) {
        let leading = self.state.text.leading;
        self.move_text(Point { x: 0.0, y: -leading });
    }

    /// Moves the text matrix right by `advance` in text space.
    fn advance(&mut self, advance: f32) {
        self.text_matrix = Transform { e: advance, ..Transform::IDENTITY }.then(self.text_matrix);
    }

    /// Moves the text matrix up by `advance` in text space.
    fn advance_vertical(&mut self, advance: f32) {
        self.text_matrix = Transform { f: advance, ..Transform::IDENTITY }.then(self.text_matrix);
    }

    /// Shows each code of `string` and moves past it.
    pub(super) fn show_text(&mut self, string: &PdfString) -> Result<()> {
        let Some(font) = self.state.text.font.clone() else {
            return self.warn("text shown with no font selected".to_owned());
        };
        let mut painting = GlyphPainting::from_mode(self.state.text.mode);
        // Hidden text still moves the pen and clips.
        if self.hidden > 0 {
            painting.fill = false;
            painting.stroke = false;
        }
        let outlines = self.device.supports_outlines();
        if painting.clip && outlines {
            self.text_clip.get_or_insert_with(Path::default);
        }
        // Glyphs filled with a pattern are gathered, in user space, and
        // filled together once the string is shown.
        let mut patterned = (painting.fill && outlines && self.state.fill.pattern.is_some()).then(Path::default);
        let pushed = self.begin_compositing();
        // Text in a hidden layer is told to no device.
        let glyphs = self.device.supports_glyphs() && self.hidden == 0;
        let color = if painting.stroke && !painting.fill {
            self.state.stroke_rgba(self.plane)
        } else {
            self.state.fill_rgba(self.plane)
        };
        let mcid = self.current_mcid();
        for code in font.codes(&string.bytes) {
            if self.stopped {
                break;
            }
            let text = &self.state.text;
            let vertical = font.vertical_metrics(code);
            let glyph_space =
                Transform { a: text.size * text.horizontal_scaling, d: text.size, f: text.rise, ..Transform::IDENTITY };
            // A vertical glyph hangs from its origin, centered below the pen.
            let to_origin = vertical.map_or(Transform::IDENTITY, |metrics| Transform {
                e: -metrics.origin.x,
                f: -metrics.origin.y,
                ..Transform::IDENTITY
            });
            let glyph_to_user = to_origin.then(glyph_space).then(self.text_matrix);
            if glyphs {
                let transform = glyph_space.then(self.text_matrix).then(self.state.ctm);
                // The outermost `/ActualText` stands for all the glyphs in
                // it: the first carries it, the rest nothing.
                let actual = self.marked.iter_mut().find_map(|marked| marked.actual_text.as_mut());
                let (unicode, continues_text) = match actual {
                    Some(actual) if actual.given => (Some(""), true),
                    Some(actual) => {
                        actual.given = true;
                        (Some(actual.text.as_str()), false)
                    }
                    None => (font.unicode(code), false),
                };
                self.glyphs_shown += 1;
                let flow = self.device.show_glyph(&ShowGlyph {
                    advance: font.width(code),
                    code,
                    color,
                    continues_text,
                    font: &font,
                    mcid,
                    origin: to_origin.then(transform).apply(Point { x: 0.0, y: 0.0 }),
                    transform,
                    unicode,
                    visible: painting.fill || painting.stroke,
                });
                self.note_flow(flow);
            }
            if outlines {
                if let Some(glyph) = font.type3_glyph(code) {
                    self.show_type3_glyph(glyph, glyph_to_user, painting)?;
                } else if let Some(outline) = font.outline(code) {
                    self.paint_glyph(&outline, glyph_to_user, painting, patterned.as_mut());
                }
            }
            let text = &self.state.text;
            let spacing = text.char_spacing + if code == SPACE { text.word_spacing } else { 0.0 };
            match vertical {
                Some(metrics) => self.advance_vertical(metrics.advance * text.size + spacing),
                None => self.advance((font.width(code) * text.size + spacing) * text.horizontal_scaling),
            }
        }
        let filled = match (patterned, self.state.fill.pattern.clone()) {
            // Type 3 glyphs paint themselves, leaving no outlines.
            (Some(outlines), Some(pattern)) if !outlines.is_empty() => {
                let path = std::mem::replace(&mut self.path, outlines);
                let filled = self.fill_pattern(&pattern, FillRule::NonZero);
                self.path = path;
                filled
            }
            _ => Ok(()),
        };
        self.end_compositing(pushed);
        filled
    }

    /// `d1`: an uncolored Type 3 glyph defines shape only; every fill and
    /// stroke inside it paints with the outer text's color and alpha, and
    /// color operators inside the procedure are ignored.
    pub(super) fn lock_type3_uncolored(&mut self) {
        if self.type3_glyphs == 0 {
            return;
        }
        self.type3_uncolored = true;
        match self.type3_pass {
            Type3Pass::Fill => {
                self.state.stroke = self.state.fill.clone();
                self.state.stroke_alpha = self.state.fill_alpha;
            }
            // Hidden as a layer turned off is, until the glyph ends.
            Type3Pass::Hidden => self.hidden += 1,
            Type3Pass::Stroke => {
                self.state.fill = self.state.stroke.clone();
                self.state.fill_alpha = self.state.stroke_alpha;
            }
        }
        self.state.color_locked = true;
    }

    /// Runs a Type 3 glyph's procedure for the paints of `painting`, as
    /// MuPDF does: once, and once more to stroke a `d1` glyph also filled.
    /// Invisible text still runs it, so a `d0` glyph paints its own colors.
    fn show_type3_glyph(
        &mut self,
        glyph: Type3Glyph<'_>,
        glyph_to_user: Transform,
        painting: GlyphPainting,
    ) -> Result<()> {
        let outer = (self.type3_pass, self.type3_uncolored);
        self.type3_pass = match (painting.fill, painting.stroke) {
            (true, _) => Type3Pass::Fill,
            (false, true) => Type3Pass::Stroke,
            (false, false) => Type3Pass::Hidden,
        };
        self.type3_uncolored = false;
        let mut drawn = self.draw_type3_glyph(glyph, glyph_to_user);
        if self.type3_pass == Type3Pass::Hidden && self.type3_uncolored {
            self.hidden -= 1;
        }
        if drawn.is_ok() && self.type3_uncolored && painting.fill && painting.stroke {
            self.type3_pass = Type3Pass::Stroke;
            drawn = self.draw_type3_glyph(glyph, glyph_to_user);
        }
        (self.type3_pass, self.type3_uncolored) = outer;
        drawn
    }

    /// Runs a Type 3 glyph's procedure as a form placed at the glyph, with
    /// the font's resources.
    fn draw_type3_glyph(&mut self, glyph: Type3Glyph<'_>, glyph_to_user: Transform) -> Result<()> {
        let id = glyph.procedure.as_reference();
        let procedure = self.store.resolve(glyph.procedure)?;
        let Ok(stream) = procedure.as_stream() else { return Ok(()) };
        let mut dict = stream.dict.clone();
        if let Some(resources) = glyph.resources.filter(|_| dict.get(b"Resources").is_none()) {
            dict.insert(b"Resources", resources.clone());
        }
        let outer = (self.state.ctm, self.text_matrix, self.line_matrix);
        // A Type 3 glyph's origin moves like any other cached glyph's.
        self.state.ctm = glyph.matrix.then(snap_glyph_origin(glyph_to_user.then(self.state.ctm)));
        // A pattern in the glyph lies in the space of the text around it.
        self.type3_glyphs += 1;
        let drawn = self.run_form_in(id, &dict, stream, Some(self.pattern_base));
        self.type3_glyphs -= 1;
        (self.state.ctm, self.text_matrix, self.line_matrix) = outer;
        drawn
    }

    /// Paints a glyph's `outline`; a fill with a pattern instead adds the
    /// outline, in user space, to `patterned`.
    fn paint_glyph(
        &mut self,
        outline: &Path,
        glyph_to_user: Transform,
        painting: GlyphPainting,
        patterned: Option<&mut Path>,
    ) {
        // Fills and clips are drawn as cached glyphs, whose origin moves;
        // strokes and pattern fills, which are not, map otherwise.
        let to_device = snap_glyph_origin(glyph_to_user.then(self.state.ctm));
        if let Some(patterned) = patterned {
            patterned.append_transformed(outline, glyph_to_user);
        } else if painting.fill {
            let color = self.state.fill_rgba(self.plane);
            let flow = self.device.fill_path(&FillPath {
                color,
                path: outline,
                rule: FillRule::NonZero,
                transform: to_device,
            });
            self.note_flow(flow);
        }
        if painting.stroke {
            // The line width is in user space, so the outline is mapped
            // there and stroked through the current matrix only.
            let path = outline.transformed(glyph_to_user);
            let color = self.state.stroke_rgba(self.plane);
            let style = &self.state.stroke_style;
            let flow = self.device.stroke_path(&StrokePath { color, path: &path, style, transform: self.state.ctm });
            self.note_flow(flow);
        }
        if painting.clip
            && let Some(clip) = &mut self.text_clip
        {
            clip.append_transformed(outline, to_device);
        }
    }

    /// `ET`: the glyphs shown in a clipping mode become the clip.
    pub(super) fn end_text(&mut self) {
        if let Some(clip) = self.text_clip.take() {
            self.device.push_clip(&ClipPath { path: &clip, rule: FillRule::NonZero, transform: Transform::IDENTITY });
            self.clips += 1;
        }
    }
}

// ========================================================================
// Glyph Placement
// ========================================================================

/// `to_device`, a glyph's em square onto device pixels, with its origin
/// moved as a glyph cache moves it: rounded to a pixel fraction
/// along each device axis, coarser for larger glyphs and finest across
/// the text. Glyphs too large to cache keep their place.
fn snap_glyph_origin(to_device: Transform) -> Transform {
    let Transform { a, b, c, d, e, f } = to_device;
    let size = (a * d - b * c).abs().sqrt();
    if size.is_nan() || size > MAX_GRID_GLYPH_SIZE {
        return to_device;
    }
    let step = |steps: &[(f32, f32)]| steps.iter().find(|&&(from, _)| size >= from).map_or(1.0, |&(_, step)| step);
    let (along, across) = (step(&ALONG_STEPS), step(&ACROSS_STEPS));
    // Text running down the page moves across x; text along it, across y.
    let x_step = if a == 0.0 && d == 0.0 { across } else { along };
    let y_step = if b == 0.0 && c == 0.0 { across } else { along };
    let snap = |value: f32, step: f32| ((value + step / 2.0) / step).floor() * step;
    Transform { e: snap(e, x_step), f: snap(f, y_step), ..to_device }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn placed(a: f32, b: f32, c: f32, d: f32) -> (f32, f32) {
        let Transform { e, f, .. } = snap_glyph_origin(Transform { a, b, c, d, e: 3.3, f: 7.4 });
        (e, f)
    }

    #[test]
    fn test_glyph_origin_snaps_finer_along_the_text_than_across() {
        // 10 pixels to the em: quarter pixels along, whole ones across.
        assert_eq!(placed(10.0, 0.0, 0.0, -10.0), (3.25, 7.0));
        // 30 pixels: half pixels along.
        assert_eq!(placed(30.0, 0.0, 0.0, -30.0), (3.5, 7.0));
        // Vertical text runs along y, so y gets the quarters.
        assert_eq!(placed(0.0, 10.0, -10.0, 0.0), (3.0, 7.5));
        // Too large to cache: left where it is.
        assert_eq!(placed(300.0, 0.0, 0.0, -300.0), (3.3, 7.4));
    }
}
