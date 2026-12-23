//! Annotations created and edited, each with an appearance stream that
//! draws it, so that every reader shows it alike.
//!
//! [`add_annotation`] writes an annotation of a common kind onto a page.
//! [`update_appearance`] draws an annotation's appearance again from its
//! dictionary, for annotations made here or by other programs, and the
//! setters change an annotation and redraw it.

use crate::internal::content::ops::{Curve, FontSelection, Op, OpReader, Point, Rectangle, write_ops};
use crate::internal::core::error::Result;
use crate::internal::core::model::{FromObject, Rect, StandardFont, encode_text, page_id, read_entry};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString, Stream};
use crate::internal::edit::paint::{color_op, number, wrap};
use crate::internal::edit::standard_text::StandardText;

// ========================================================================
// Constants
// ========================================================================

/// `/F`: print the annotation with the page.
const FLAG_PRINT: i64 = 1 << 2;
/// How far the control points of a quarter ellipse lie along its tangents,
/// as a share of the radius.
const KAPPA: f64 = 0.552_284_749_830_793_4;
/// The colors an annotation gets unless it is given one.
const YELLOW: [f64; 3] = [1.0, 1.0, 0.0];
const RED: [f64; 3] = [1.0, 0.0, 0.0];
const BLACK: [f64; 3] = [0.0, 0.0, 0.0];
/// The width of a border unless one is given, in points.
const DEFAULT_BORDER: f64 = 1.0;
/// The font size of free text whose `/DA` gives none.
const DEFAULT_FONT_SIZE: f64 = 12.0;
/// Space between free text and its rectangle, in points.
const TEXT_PADDING: f64 = 2.0;
/// The distance between baselines of free text, in ems.
const LEADING: f64 = 1.2;
/// Helvetica's ascent and cap height, in ems: where the first baseline of
/// free text goes, and how a stamp label is centered.
const ASCENT: f64 = 0.718;
const CAP_HEIGHT: f64 = 0.718;
/// Where across a text markup quad, from its bottom as a share of its
/// height, an underline and a strike-out run.
const UNDERLINE_RISE: f64 = 0.08;
const STRIKE_OUT_RISE: f64 = 0.4;
/// The width of an underline, strike-out or squiggle, as a share of the
/// quad's height, and the least it is.
const MARKUP_LINE_SHARE: f64 = 1.0 / 16.0;
const MIN_MARKUP_LINE: f64 = 0.5;
/// A squiggle's wavelength and height, as shares of the quad's height.
const SQUIGGLE_PERIOD: f64 = 1.0 / 3.0;
const SQUIGGLE_HEIGHT: f64 = 1.0 / 12.0;
/// The note icon: its outline width, and its text lines at these heights
/// as shares of the icon, inset by this share on each side.
const NOTE_OUTLINE: f64 = 0.5;
const NOTE_LINES: [f64; 3] = [0.3, 0.5, 0.7];
const NOTE_LINE_INSET: f64 = 0.2;
/// A stamp: the least border width, and the label's greatest size as a
/// share of the stamp's height.
const MIN_STAMP_BORDER: f64 = 2.0;
const STAMP_LABEL_SHARE: f64 = 0.5;
/// The names of the fonts in appearance resources.
const REGULAR_FONT: &[u8] = b"Helv";
const BOLD_FONT: &[u8] = b"HeBo";
const STATE: &[u8] = b"GS0";

// ========================================================================
// Data Structures
// ========================================================================

/// What an annotation is, with where it lies, in default user space.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum AnnotationKind {
    /// An ellipse filling the rectangle: `/Circle`.
    Circle(Rect),
    /// Text written on the page: `/FreeText`, its text the contents.
    FreeText(FreeText),
    /// Highlighted areas, such as lines of text: `/Highlight`.
    Highlight(Vec<Rect>),
    /// Freehand strokes, each a list of points: `/Ink`.
    Ink(Vec<Vec<[f64; 2]>>),
    /// A straight line between two points: `/Line`.
    Line([[f64; 2]; 2]),
    /// A note icon whose contents a viewer opens: `/Text`.
    Note(Rect),
    /// A closed shape through the points: `/Polygon`.
    Polygon(Vec<[f64; 2]>),
    /// An open line through the points: `/PolyLine`.
    PolyLine(Vec<[f64; 2]>),
    /// A rectangle: `/Square`.
    Square(Rect),
    /// Areas underlined with a wavy line: `/Squiggly`.
    Squiggly(Vec<Rect>),
    /// A rubber stamp with a label: `/Stamp`.
    Stamp(Stamp),
    /// Areas struck through: `/StrikeOut`.
    StrikeOut(Vec<Rect>),
    /// Areas underlined: `/Underline`.
    Underline(Vec<Rect>),
}

/// Free text: where it goes and its size, in Helvetica.
#[derive(Clone, Debug, PartialEq)]
pub struct FreeText {
    /// The font size, in points.
    pub font_size: f64,
    /// The box the text wraps in.
    pub rect: Rect,
}

/// A rubber stamp.
#[derive(Clone, Debug, PartialEq)]
pub struct Stamp {
    /// What it says, such as `Approved` or `Not Approved`; written as its
    /// `/Name` with the spaces taken out, and drawn in capitals.
    pub label: String,
    /// Where it goes.
    pub rect: Rect,
}

/// An annotation to add, made with [`NewAnnotation::new`] and then
/// changed field by field.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct NewAnnotation {
    /// Who wrote it.
    pub author: Option<String>,
    /// The width of its lines and borders, in points; 0 draws none. Free
    /// text has no border unless it is given one.
    pub border_width: f64,
    /// Its RGB color, each component from 0 to 1: the lines and borders,
    /// the highlight, the note icon, or the color of free text.
    pub color: [f64; 3],
    /// Its text: the note a viewer shows, or the text free text writes.
    pub contents: Option<String>,
    /// The RGB color that fills a circle, square or polygon, if any.
    pub interior: Option<[f64; 3]>,
    /// What it is and where it lies.
    pub kind: AnnotationKind,
    /// How opaque it is, from 0 to 1.
    pub opacity: f64,
}

/// An appearance: what it draws, and the resources that needs.
#[derive(Debug, Default)]
struct Drawing {
    ops: Vec<Op>,
    resources: Dictionary,
}

/// The entries of an annotation that its appearance is drawn from.
#[derive(Debug)]
struct Look {
    /// The `/C` components.
    color: Option<Vec<f64>>,
    /// The `/IC` components.
    interior: Option<Vec<f64>>,
    opacity: f64,
    rect: Rect,
    width: f64,
}

// ========================================================================
// Adding
// ========================================================================

/// Adds `annotation` to the page at `index`, with its appearance, and
/// returns its object.
pub fn add_annotation(store: &mut Store, index: usize, annotation: &NewAnnotation) -> Result<ObjectId> {
    let page = page_id(store, index)?;
    let mut dict = annotation.dictionary();
    dict.insert(b"P", Object::Reference(page));
    let id = store.insert(Object::Dictionary(dict));
    update_appearance(store, id)?;
    let mut page_dict = store.get(page)?.as_dict()?.clone();
    let mut entries = match store.get_key(&page_dict, b"Annots")? {
        Some(entries) => entries.as_array().map(<[Object]>::to_vec).unwrap_or_default(),
        None => Vec::new(),
    };
    entries.push(Object::Reference(id));
    // The page gets an array of its own, in case another page shares one.
    page_dict.insert(b"Annots", Object::Array(entries));
    store.update(page, Object::Dictionary(page_dict));
    Ok(id)
}

// ========================================================================
// Editing
// ========================================================================

/// Sets the text of annotation `id`, or removes it, and draws it again.
pub fn set_annotation_contents(store: &mut Store, id: ObjectId, contents: Option<&str>) -> Result<()> {
    let mut dict = store.get(id)?.as_dict()?.clone();
    match contents {
        Some(contents) => dict.insert(b"Contents", Object::String(encode_text(contents))),
        None => drop(dict.remove(b"Contents")),
    }
    store.update(id, Object::Dictionary(dict));
    update_appearance(store, id).map(drop)
}

/// Sets the RGB color of annotation `id` and draws it again: the text
/// color for free text, `/C` for the others.
pub fn set_annotation_color(store: &mut Store, id: ObjectId, color: [f64; 3]) -> Result<()> {
    let mut dict = store.get(id)?.as_dict()?.clone();
    if dict.get(b"Subtype").and_then(|subtype| subtype.as_name().ok()) == Some(b"FreeText") {
        let size = free_text_style(store, &dict)?.0;
        dict.insert(b"DA", Object::String(encode_text(&default_appearance(size, color))));
    } else {
        dict.insert(b"C", numbers(&color));
    }
    store.update(id, Object::Dictionary(dict));
    update_appearance(store, id).map(drop)
}

/// Draws the appearance of annotation `id` again from its dictionary.
/// Returns false, changing nothing, for a kind this module does not draw,
/// such as links and form fields, or one without a `/Rect`.
pub fn update_appearance(store: &mut Store, id: ObjectId) -> Result<bool> {
    let mut dict = store.get(id)?.as_dict()?.clone();
    let subtype: Option<Name> = read_entry(store, &dict, b"Subtype")?;
    let rect: Option<Rect> = read_entry(store, &dict, b"Rect")?;
    let (Some(subtype), Some(rect)) = (subtype, rect) else { return Ok(false) };
    let style: Option<Dictionary> = read_entry(store, &dict, b"BS")?;
    let style_width = match style.as_ref() {
        Some(style) => read_entry::<f64>(store, style, b"W")?,
        None => None,
    };
    let border: Option<Vec<f64>> = read_entry(store, &dict, b"Border")?;
    let width =
        style_width.or_else(|| border.as_ref().and_then(|border| border.get(2).copied())).unwrap_or(DEFAULT_BORDER);
    let look = Look {
        color: read_entry(store, &dict, b"C")?,
        interior: read_entry(store, &dict, b"IC")?,
        opacity: read_entry(store, &dict, b"CA")?.unwrap_or(1.0),
        rect,
        width,
    };
    let drawing = match subtype.as_bytes() {
        b"Circle" => look.shape(ellipse(look.inset())),
        b"FreeText" => look.free_text(store, &dict)?,
        b"Highlight" => look.highlight(&points(store, &dict, b"QuadPoints")?),
        b"Ink" => look.ink(&ink_strokes(store, &dict)?),
        b"Line" => look.lines(&points(store, &dict, b"L")?, false),
        b"Polygon" => look.polygon(&points(store, &dict, b"Vertices")?),
        b"PolyLine" => look.lines(&points(store, &dict, b"Vertices")?, false),
        b"Square" => {
            let inset = look.inset();
            look.shape(vec![Op::AppendRectangle(rectangle(&inset))])
        }
        b"Squiggly" => look.markup(&points(store, &dict, b"QuadPoints")?, Markup::Squiggly),
        b"Stamp" => look.stamp(&dict),
        b"StrikeOut" => look.markup(&points(store, &dict, b"QuadPoints")?, Markup::StrikeOut),
        b"Text" => look.note(),
        b"Underline" => look.markup(&points(store, &dict, b"QuadPoints")?, Markup::Underline),
        _ => return Ok(false),
    };
    let mut ops = Vec::with_capacity(drawing.ops.len() + 2);
    ops.push(Op::SaveState);
    ops.extend(drawing.ops);
    ops.push(Op::RestoreState);
    let form = Dictionary::from_iter([
        (Name::from(b"Type"), name(b"XObject")),
        (Name::from(b"Subtype"), name(b"Form")),
        (Name::from(b"BBox"), numbers(&[rect.x0, rect.y0, rect.x1, rect.y1])),
        (Name::from(b"Resources"), Object::Dictionary(drawing.resources)),
    ]);
    let appearance = store.insert(Object::Stream(Stream::new(form, write_ops(&ops))));
    dict.insert(b"AP", Object::Dictionary(Dictionary::from_iter([(Name::from(b"N"), Object::Reference(appearance))])));
    store.update(id, Object::Dictionary(dict));
    Ok(true)
}

// ========================================================================
// NewAnnotation
// ========================================================================

impl NewAnnotation {
    /// An annotation of `kind`: highlights and notes yellow, free text
    /// black, the rest red; lines 1 point wide and free text without a
    /// border; opaque.
    #[must_use]
    pub fn new(kind: AnnotationKind) -> Self {
        let color = match kind {
            AnnotationKind::Highlight(_) | AnnotationKind::Note(_) => YELLOW,
            AnnotationKind::FreeText(_) => BLACK,
            _ => RED,
        };
        let border_width = if matches!(kind, AnnotationKind::FreeText(_)) { 0.0 } else { DEFAULT_BORDER };
        Self { author: None, border_width, color, contents: None, interior: None, kind, opacity: 1.0 }
    }

    /// The annotation dictionary, without its page or appearance.
    fn dictionary(&self) -> Dictionary {
        let (subtype, rect): (&[u8], Rect) = match &self.kind {
            AnnotationKind::Circle(rect) => (b"Circle", *rect),
            AnnotationKind::FreeText(free) => (b"FreeText", free.rect),
            AnnotationKind::Highlight(areas) => (b"Highlight", union(areas)),
            AnnotationKind::Ink(strokes) => (b"Ink", self.around(strokes.iter().flatten())),
            AnnotationKind::Line(ends) => (b"Line", self.around(ends)),
            AnnotationKind::Note(rect) => (b"Text", *rect),
            AnnotationKind::Polygon(vertices) => (b"Polygon", self.around(vertices)),
            AnnotationKind::PolyLine(vertices) => (b"PolyLine", self.around(vertices)),
            AnnotationKind::Square(rect) => (b"Square", *rect),
            AnnotationKind::Squiggly(areas) => (b"Squiggly", union(areas)),
            AnnotationKind::Stamp(stamp) => (b"Stamp", stamp.rect),
            AnnotationKind::StrikeOut(areas) => (b"StrikeOut", union(areas)),
            AnnotationKind::Underline(areas) => (b"Underline", union(areas)),
        };
        let mut dict = Dictionary::from_iter([
            (Name::from(b"Type"), name(b"Annot")),
            (Name::from(b"Subtype"), name(subtype)),
            (Name::from(b"Rect"), numbers(&[rect.x0, rect.y0, rect.x1, rect.y1])),
            (Name::from(b"F"), Object::Integer(FLAG_PRINT)),
            (
                Name::from(b"BS"),
                Object::Dictionary(Dictionary::from_iter([(Name::from(b"W"), Object::Real(self.border_width))])),
            ),
        ]);
        if self.opacity < 1.0 {
            dict.insert(b"CA", Object::Real(self.opacity));
        }
        if let Some(contents) = &self.contents {
            dict.insert(b"Contents", Object::String(encode_text(contents)));
        }
        if let Some(author) = &self.author {
            dict.insert(b"T", Object::String(encode_text(author)));
        }
        if let Some(interior) = &self.interior {
            dict.insert(b"IC", numbers(interior));
        }
        match &self.kind {
            AnnotationKind::FreeText(free) => {
                let appearance = default_appearance(free.font_size, self.color);
                dict.insert(b"DA", Object::String(encode_text(&appearance)));
            }
            _ => dict.insert(b"C", numbers(&self.color)),
        }
        match &self.kind {
            AnnotationKind::Highlight(areas)
            | AnnotationKind::Squiggly(areas)
            | AnnotationKind::StrikeOut(areas)
            | AnnotationKind::Underline(areas) => {
                // Each area's corners: top left, top right, bottom left,
                // bottom right, as Acrobat writes them.
                let quads: Vec<f64> = areas
                    .iter()
                    .flat_map(|area| [area.x0, area.y1, area.x1, area.y1, area.x0, area.y0, area.x1, area.y0])
                    .collect();
                dict.insert(b"QuadPoints", numbers(&quads));
            }
            AnnotationKind::Ink(strokes) => {
                let strokes = strokes.iter().map(|stroke| numbers(&stroke.concat())).collect();
                dict.insert(b"InkList", Object::Array(strokes));
            }
            AnnotationKind::Line(ends) => dict.insert(b"L", numbers(&ends.concat())),
            AnnotationKind::Note(_) => {
                dict.insert(b"Name", name(b"Note"));
                dict.insert(b"Open", Object::Boolean(false));
            }
            AnnotationKind::Polygon(vertices) | AnnotationKind::PolyLine(vertices) => {
                dict.insert(b"Vertices", numbers(&vertices.concat()));
            }
            AnnotationKind::Stamp(stamp) => {
                let label: String = stamp.label.chars().filter(char::is_ascii_alphanumeric).collect();
                dict.insert(b"Name", Object::Name(Name::from(label.into_bytes())));
            }
            AnnotationKind::Circle(_) | AnnotationKind::FreeText(_) | AnnotationKind::Square(_) => {}
        }
        dict
    }

    /// The box around `points`, wide enough for the lines through them.
    fn around<'a>(&self, points: impl IntoIterator<Item = &'a [f64; 2]>) -> Rect {
        let margin = self.border_width.max(DEFAULT_BORDER);
        let mut bounds = Rect { x0: f64::INFINITY, x1: f64::NEG_INFINITY, y0: f64::INFINITY, y1: f64::NEG_INFINITY };
        for &[x, y] in points {
            bounds = Rect { x0: bounds.x0.min(x), x1: bounds.x1.max(x), y0: bounds.y0.min(y), y1: bounds.y1.max(y) };
        }
        if !bounds.x0.is_finite() {
            return Rect { x0: 0.0, x1: 0.0, y0: 0.0, y1: 0.0 };
        }
        Rect { x0: bounds.x0 - margin, x1: bounds.x1 + margin, y0: bounds.y0 - margin, y1: bounds.y1 + margin }
    }
}

// ========================================================================
// Look
// ========================================================================

/// How a text markup quad is marked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Markup {
    Squiggly,
    StrikeOut,
    Underline,
}

impl Look {
    /// The rectangle less half the border on each side, where a border's
    /// middle runs.
    fn inset(&self) -> Rect {
        let half = (self.width / 2.0).min(self.rect.x1 - self.rect.x0).min(self.rect.y1 - self.rect.y0);
        Rect { x0: self.rect.x0 + half, x1: self.rect.x1 - half, y0: self.rect.y0 + half, y1: self.rect.y1 - half }
    }

    /// The drawing's start: the opacity, and for a highlight the blend
    /// that keeps the text under it legible.
    fn begin(&self, multiply: bool) -> Drawing {
        let mut drawing = Drawing::default();
        if self.opacity >= 1.0 && !multiply {
            return drawing;
        }
        let mut state = Dictionary::new();
        if self.opacity < 1.0 {
            state.insert(b"CA", Object::Real(self.opacity));
            state.insert(b"ca", Object::Real(self.opacity));
        }
        if multiply {
            state.insert(b"BM", name(b"Multiply"));
        }
        drawing.resources.insert(
            b"ExtGState",
            Object::Dictionary(Dictionary::from_iter([(Name::from(STATE), Object::Dictionary(state))])),
        );
        drawing.ops.push(Op::SetGraphicsState(Name::from(STATE)));
        drawing
    }

    /// The colors and line width set, and whether there is a fill and a
    /// stroke to paint.
    fn paint_setup(&self, drawing: &mut Drawing, fillable: bool) -> (bool, bool) {
        let stroke = self.width > 0.0 && self.color.as_deref().and_then(|color| color_op(color, true)).is_some();
        let fill = fillable && self.interior.as_deref().and_then(|color| color_op(color, false)).is_some();
        if stroke {
            drawing.ops.extend(self.color.as_deref().and_then(|color| color_op(color, true)));
            drawing.ops.push(Op::SetLineWidth(number(self.width)));
        }
        if fill {
            drawing.ops.extend(self.interior.as_deref().and_then(|color| color_op(color, false)));
        }
        (fill, stroke)
    }

    /// A closed path, filled with `/IC` and stroked with `/C`.
    fn shape(&self, path: Vec<Op>) -> Drawing {
        let mut drawing = self.begin(false);
        let (fill, stroke) = self.paint_setup(&mut drawing, true);
        if !fill && !stroke {
            return drawing;
        }
        drawing.ops.extend(path);
        drawing.ops.push(match (fill, stroke) {
            (true, true) => Op::FillStrokeNonZero,
            (true, false) => Op::FillNonZero,
            (false, _) => Op::Stroke,
        });
        drawing
    }

    fn polygon(&self, vertices: &[[f64; 2]]) -> Drawing {
        let mut path = polyline(vertices);
        if path.is_empty() {
            return Drawing::default();
        }
        path.push(Op::ClosePath);
        self.shape(path)
    }

    /// An open line through `points`, stroked; round at its ends and
    /// corners when `round`.
    fn lines(&self, points: &[[f64; 2]], round: bool) -> Drawing {
        self.strokes(&[points.to_vec()], round)
    }

    fn ink(&self, strokes: &[Vec<[f64; 2]>]) -> Drawing {
        self.strokes(strokes, true)
    }

    fn strokes(&self, strokes: &[Vec<[f64; 2]>], round: bool) -> Drawing {
        let mut drawing = self.begin(false);
        let (_, stroke) = self.paint_setup(&mut drawing, false);
        if !stroke {
            return drawing;
        }
        if round {
            drawing.ops.extend([Op::SetLineCap(1), Op::SetLineJoin(1)]);
        }
        for points in strokes {
            drawing.ops.extend(polyline(points));
        }
        drawing.ops.push(Op::Stroke);
        drawing
    }

    /// Each quad filled with `/C`, multiplied over what lies below.
    fn highlight(&self, corners: &[[f64; 2]]) -> Drawing {
        let mut drawing = self.begin(true);
        let Some(color) = self.color.as_deref().and_then(|color| color_op(color, false)) else { return drawing };
        drawing.ops.push(color);
        for &[top_left, top_right, bottom_left, bottom_right] in corners.as_chunks::<4>().0 {
            drawing.ops.extend(polyline(&[top_left, top_right, bottom_right, bottom_left]));
            drawing.ops.push(Op::ClosePath);
        }
        drawing.ops.push(Op::FillNonZero);
        drawing
    }

    /// A line under, through or wavy under each quad, in `/C`.
    fn markup(&self, corners: &[[f64; 2]], markup: Markup) -> Drawing {
        let mut drawing = self.begin(false);
        let Some(color) = self.color.as_deref().and_then(|color| color_op(color, true)) else { return drawing };
        drawing.ops.push(color);
        for &[top_left, _, bottom_left, bottom_right] in corners.as_chunks::<4>().0 {
            let up = [top_left[0] - bottom_left[0], top_left[1] - bottom_left[1]];
            let height = up[0].hypot(up[1]);
            if height <= 0.0 {
                continue;
            }
            let at = |point: [f64; 2], share: f64| [point[0] + up[0] * share, point[1] + up[1] * share];
            drawing.ops.push(Op::SetLineWidth(number((height * MARKUP_LINE_SHARE).max(MIN_MARKUP_LINE))));
            match markup {
                Markup::StrikeOut => {
                    drawing
                        .ops
                        .extend(polyline(&[at(bottom_left, STRIKE_OUT_RISE), at(bottom_right, STRIKE_OUT_RISE)]));
                }
                Markup::Underline => {
                    drawing.ops.extend(polyline(&[at(bottom_left, UNDERLINE_RISE), at(bottom_right, UNDERLINE_RISE)]));
                }
                Markup::Squiggly => {
                    let start = at(bottom_left, UNDERLINE_RISE);
                    let along = [bottom_right[0] - bottom_left[0], bottom_right[1] - bottom_left[1]];
                    let length = along[0].hypot(along[1]);
                    let half_period = height * SQUIGGLE_PERIOD / 2.0;
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "a count of half waves along a line on a page"
                    )]
                    let steps = (length / half_period).ceil().max(1.0) as usize;
                    let wave: Vec<[f64; 2]> = (0..=steps)
                        .map(|step| {
                            #[expect(
                                clippy::cast_precision_loss,
                                reason = "a count of half waves along a line on a page"
                            )]
                            let share = (step as f64 / steps as f64).min(1.0);
                            let lift = if step % 2 == 0 { 0.0 } else { SQUIGGLE_HEIGHT };
                            let point = [start[0] + along[0] * share, start[1] + along[1] * share];
                            at(point, lift)
                        })
                        .collect();
                    drawing.ops.extend(polyline(&wave));
                }
            }
            drawing.ops.push(Op::Stroke);
        }
        drawing
    }

    /// A note icon: a box in `/C` with lines of text in it.
    fn note(&self) -> Drawing {
        let mut drawing = self.begin(false);
        let rect = self.rect;
        let (width, height) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
        let fill = self.color.as_deref().and_then(|color| color_op(color, false)).unwrap_or(Op::SetFillRgb([1.0; 3]));
        let inset = NOTE_OUTLINE / 2.0;
        drawing.ops.extend([
            fill,
            Op::SetStrokeGray(0.0),
            Op::SetLineWidth(number(NOTE_OUTLINE)),
            Op::AppendRectangle(rectangle(&Rect {
                x0: rect.x0 + inset,
                x1: rect.x1 - inset,
                y0: rect.y0 + inset,
                y1: rect.y1 - inset,
            })),
            Op::FillStrokeNonZero,
        ]);
        for share in NOTE_LINES {
            let y = rect.y0 + height * share;
            drawing
                .ops
                .extend(polyline(&[[rect.x0 + width * NOTE_LINE_INSET, y], [rect.x1 - width * NOTE_LINE_INSET, y]]));
        }
        drawing.ops.push(Op::Stroke);
        drawing
    }

    /// The contents in Helvetica, wrapped to the rectangle, with a border
    /// in the text color if the border has a width.
    fn free_text(&self, store: &Store, dict: &Dictionary) -> Result<Drawing> {
        let mut drawing = self.begin(false);
        let (size, color) = free_text_style(store, dict)?;
        if self.width > 0.0
            && let Some(border) = color_op(&color, true)
        {
            drawing.ops.extend([
                border,
                Op::SetLineWidth(number(self.width)),
                Op::AppendRectangle(rectangle(&self.inset())),
                Op::Stroke,
            ]);
        }
        let contents: String = read_entry(store, dict, b"Contents")?.unwrap_or_default();
        let font = StandardText::new(StandardFont::Helvetica);
        let room = self.rect.x1 - self.rect.x0 - 2.0 * TEXT_PADDING;
        let lines = wrap(&contents, room, |text| f64::from(font.width(text)) * size);
        drawing.resources.insert(
            b"Font",
            Object::Dictionary(Dictionary::from_iter([(
                Name::from(REGULAR_FONT),
                Object::Dictionary(font.dictionary()),
            )])),
        );
        drawing.ops.extend([
            Op::AppendRectangle(rectangle(&self.rect)),
            Op::ClipNonZero,
            Op::EndPath,
            Op::BeginText,
            Op::SetFont(FontSelection { name: Name::from(REGULAR_FONT), size: number(size) }),
        ]);
        drawing.ops.extend(color_op(&color, false));
        let first =
            Point { x: number(self.rect.x0 + TEXT_PADDING), y: number(self.rect.y1 - TEXT_PADDING - size * ASCENT) };
        for (index, line) in lines.iter().enumerate() {
            let step = if index == 0 { first } else { Point { x: 0.0, y: number(-size * LEADING) } };
            drawing.ops.extend([Op::MoveText(step), Op::ShowText(font.encode(line))]);
        }
        drawing.ops.push(Op::EndText);
        Ok(drawing)
    }

    /// A box in `/C` with the `/Name` in bold capitals, as large as fits.
    fn stamp(&self, dict: &Dictionary) -> Drawing {
        let mut drawing = self.begin(false);
        let color = self.color.clone().unwrap_or_else(|| RED.to_vec());
        let width = self.width.max(MIN_STAMP_BORDER);
        let rect = self.rect;
        let inset = width / 2.0;
        drawing.ops.extend(color_op(&color, true));
        drawing.ops.extend(color_op(&color, false));
        drawing.ops.extend([
            Op::SetLineWidth(number(width)),
            Op::AppendRectangle(rectangle(&Rect {
                x0: rect.x0 + inset,
                x1: rect.x1 - inset,
                y0: rect.y0 + inset,
                y1: rect.y1 - inset,
            })),
            Op::Stroke,
        ]);
        let name = dict.get(b"Name").and_then(|name| name.as_name().ok()).unwrap_or(b"Draft");
        let label = stamp_label(&String::from_utf8_lossy(name));
        let font = StandardText::new(StandardFont::HelveticaBold);
        let ems = f64::from(font.width(&label));
        let room = rect.x1 - rect.x0 - 4.0 * width;
        let height = rect.y1 - rect.y0;
        let size = if ems > 0.0 { (room / ems).min(height * STAMP_LABEL_SHARE) } else { height * STAMP_LABEL_SHARE };
        if size <= 0.0 {
            return drawing;
        }
        drawing.resources.insert(
            b"Font",
            Object::Dictionary(Dictionary::from_iter([(Name::from(BOLD_FONT), Object::Dictionary(font.dictionary()))])),
        );
        let origin = Point {
            x: number(rect.x0 + (rect.x1 - rect.x0 - ems * size) / 2.0),
            y: number(rect.y0 + (height - size * CAP_HEIGHT) / 2.0),
        };
        drawing.ops.extend([
            Op::BeginText,
            Op::SetFont(FontSelection { name: Name::from(BOLD_FONT), size: number(size) }),
            Op::MoveText(origin),
            Op::ShowText(font.encode(&label)),
            Op::EndText,
        ]);
        drawing
    }
}

// ========================================================================
// Reading entries
// ========================================================================

/// The numbers of the array `key` of `dict` as points.
fn points(store: &Store, dict: &Dictionary, key: &[u8]) -> Result<Vec<[f64; 2]>> {
    let Some(entry) = dict.get(key) else { return Ok(Vec::new()) };
    let numbers = Vec::<f64>::from_object(store, entry)?.unwrap_or_default();
    Ok(numbers.as_chunks::<2>().0.to_vec())
}

/// The strokes of `/InkList`.
fn ink_strokes(store: &Store, dict: &Dictionary) -> Result<Vec<Vec<[f64; 2]>>> {
    let Some(entry) = dict.get(b"InkList") else { return Ok(Vec::new()) };
    let strokes = Vec::<Vec<f64>>::from_object(store, entry)?.unwrap_or_default();
    Ok(strokes.iter().map(|stroke| stroke.as_chunks::<2>().0.to_vec()).collect())
}

/// The font size and text color that free text's `/DA` sets.
fn free_text_style(store: &Store, dict: &Dictionary) -> Result<(f64, Vec<f64>)> {
    let appearance: Option<PdfString> = read_entry(store, dict, b"DA")?;
    let mut size = DEFAULT_FONT_SIZE;
    let mut color = BLACK.to_vec();
    if let Some(appearance) = appearance {
        for op in OpReader::new(&appearance.bytes, store.limits()).flatten() {
            match op {
                Op::SetFont(font) if font.size > 0.0 => size = f64::from(font.size),
                Op::SetFillGray(gray) => color = vec![f64::from(gray)],
                Op::SetFillRgb(rgb) => color = rgb.map(f64::from).to_vec(),
                Op::SetFillCmyk(cmyk) => color = cmyk.map(f64::from).to_vec(),
                _ => {}
            }
        }
    }
    Ok((size, color))
}

// ========================================================================
// Helpers
// ========================================================================

/// The `/DA` of free text: Helvetica at `size` in `color`.
fn default_appearance(size: f64, [red, green, blue]: [f64; 3]) -> String {
    format!("/{} {size} Tf {red} {green} {blue} rg", String::from_utf8_lossy(REGULAR_FONT))
}

/// The path through `points`: a move to the first and lines to the rest.
fn polyline(points: &[[f64; 2]]) -> Vec<Op> {
    points
        .iter()
        .enumerate()
        .map(|(index, &point)| if index == 0 { Op::MoveTo(point_at(point)) } else { Op::LineTo(point_at(point)) })
        .collect()
}

/// The ellipse filling `rect`, as four Bézier curves.
fn ellipse(rect: Rect) -> Vec<Op> {
    let (center_x, center_y) = (f64::midpoint(rect.x0, rect.x1), f64::midpoint(rect.y0, rect.y1));
    let (radius_x, radius_y) = ((rect.x1 - rect.x0) / 2.0, (rect.y1 - rect.y0) / 2.0);
    let (handle_x, handle_y) = (radius_x * KAPPA, radius_y * KAPPA);
    let curve = |control1: [f64; 2], control2: [f64; 2], end: [f64; 2]| {
        Op::CurveTo(Curve { control1: point_at(control1), control2: point_at(control2), end: point_at(end) })
    };
    let (left, right, bottom, top) =
        (center_x - radius_x, center_x + radius_x, center_y - radius_y, center_y + radius_y);
    vec![
        Op::MoveTo(point_at([right, center_y])),
        curve([right, center_y + handle_y], [center_x + handle_x, top], [center_x, top]),
        curve([center_x - handle_x, top], [left, center_y + handle_y], [left, center_y]),
        curve([left, center_y - handle_y], [center_x - handle_x, bottom], [center_x, bottom]),
        curve([center_x + handle_x, bottom], [right, center_y - handle_y], [right, center_y]),
        Op::ClosePath,
    ]
}

/// The words of a stamp name in capitals: `NotApproved` is `NOT APPROVED`.
fn stamp_label(name: &str) -> String {
    let mut label = String::with_capacity(name.len() + 4);
    for (index, ch) in name.chars().enumerate() {
        if index > 0 && ch.is_ascii_uppercase() {
            label.push(' ');
        }
        label.push(ch.to_ascii_uppercase());
    }
    label
}

/// The box around all of `areas`.
fn union(areas: &[Rect]) -> Rect {
    areas
        .iter()
        .copied()
        .reduce(|a, b| Rect { x0: a.x0.min(b.x0), x1: a.x1.max(b.x1), y0: a.y0.min(b.y0), y1: a.y1.max(b.y1) })
        .unwrap_or(Rect { x0: 0.0, x1: 0.0, y0: 0.0, y1: 0.0 })
}

fn rectangle(rect: &Rect) -> Rectangle {
    Rectangle {
        height: number(rect.y1 - rect.y0),
        width: number(rect.x1 - rect.x0),
        x: number(rect.x0),
        y: number(rect.y0),
    }
}

fn point_at([x, y]: [f64; 2]) -> Point {
    Point { x: number(x), y: number(y) }
}

fn numbers(values: &[f64]) -> Object {
    Object::Array(values.iter().map(|&value| Object::Real(value)).collect())
}

fn name(bytes: &[u8]) -> Object {
    Object::Name(Name::from(bytes))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::document::Document;
    use crate::internal::core::limits::Limits;
    use crate::internal::core::model::{annotations, pages};
    use crate::internal::edit::builder::DocumentBuilder;

    use super::*;

    fn one_page() -> Document {
        let mut builder = DocumentBuilder::new();
        builder.add_page(200.0, 200.0);
        builder.finish().unwrap()
    }

    fn area(x0: f64, y0: f64, x1: f64, y1: f64) -> Rect {
        Rect { x0, x1, y0, y1 }
    }

    /// The operators of the normal appearance of annotation `id`.
    fn appearance(store: &Store, id: ObjectId) -> (Dictionary, Vec<Op>) {
        let annotation = store.get(id).unwrap();
        let appearances = annotation.as_dict().unwrap().get(b"AP").unwrap().as_dict().unwrap();
        let form = store.get(appearances.get(b"N").and_then(Object::as_reference).unwrap()).unwrap();
        let stream = form.as_stream().unwrap();
        let ops = OpReader::new(&stream.data, &Limits::default()).collect::<Result<Vec<_>>>().unwrap();
        (stream.dict.clone(), ops)
    }

    #[test]
    fn test_added_shape_is_listed_with_an_appearance_over_its_rect() {
        let mut document = one_page();
        let mut square = NewAnnotation::new(AnnotationKind::Square(area(10.0, 20.0, 60.0, 50.0)));
        square.interior = Some([0.0, 0.0, 1.0]);
        square.contents = Some("Box".to_owned());
        let id = add_annotation(document.store_mut(), 0, &square).unwrap();
        let store = document.store();
        let listed = annotations(store, &pages(store).unwrap()[0]).unwrap();
        assert_eq!((listed[0].id, listed[0].subtype.as_str()), (Some(id), "Square"));
        assert_eq!(listed[0].contents.as_deref(), Some("Box"));
        let (form, ops) = appearance(store, id);
        assert_eq!(
            Vec::<f64>::from_object(store, form.get(b"BBox").unwrap()).unwrap(),
            Some(vec![10.0, 20.0, 60.0, 50.0])
        );
        // The border's middle runs half its width inside the rect.
        let inset = Rectangle { height: 29.0, width: 49.0, x: 10.5, y: 20.5 };
        assert!(ops.contains(&Op::AppendRectangle(inset)), "{ops:?}");
        assert!(ops.contains(&Op::FillStrokeNonZero));
    }

    #[test]
    fn test_points_set_the_rect_wide_enough_for_the_line() {
        let mut ink = NewAnnotation::new(AnnotationKind::Ink(vec![vec![[10.0, 10.0], [30.0, 50.0]]]));
        ink.border_width = 4.0;
        let rect = Rect::from_object(&Store::new(Limits::default()), ink.dictionary().get(b"Rect").unwrap()).unwrap();
        assert_eq!(rect, Some(area(6.0, 6.0, 34.0, 54.0)));
    }

    #[test]
    fn test_text_markup_quads_and_lines_follow_each_area() {
        let mut document = one_page();
        let areas = vec![area(10.0, 100.0, 90.0, 116.0), area(10.0, 80.0, 50.0, 96.0)];
        let id =
            add_annotation(document.store_mut(), 0, &NewAnnotation::new(AnnotationKind::Underline(areas))).unwrap();
        let store = document.store();
        let annotation = store.get(id).unwrap();
        let quads = Vec::<f64>::from_object(store, annotation.as_dict().unwrap().get(b"QuadPoints").unwrap()).unwrap();
        assert_eq!(quads.unwrap()[..8], [10.0, 116.0, 90.0, 116.0, 10.0, 100.0, 90.0, 100.0]);
        let (_, ops) = appearance(store, id);
        let starts: Vec<Point> =
            ops.iter().filter_map(|op| if let Op::MoveTo(point) = op { Some(*point) } else { None }).collect();
        // One underline per area, a little above its bottom.
        assert_eq!(starts.len(), 2);
        assert!((starts[0].y - 101.28).abs() < 1e-3 && (starts[1].y - 81.28).abs() < 1e-3, "{starts:?}");
    }

    #[test]
    fn test_free_text_wraps_and_is_drawn_again_when_changed() {
        let mut document = one_page();
        let mut note = NewAnnotation::new(AnnotationKind::FreeText(FreeText {
            font_size: 10.0,
            rect: area(0.0, 0.0, 60.0, 80.0),
        }));
        note.contents = Some("one two three four five".to_owned());
        let id = add_annotation(document.store_mut(), 0, &note).unwrap();
        let shown = |store: &Store| appearance(store, id).1.iter().filter(|op| matches!(op, Op::ShowText(_))).count();
        assert!(shown(document.store()) > 1);
        set_annotation_contents(document.store_mut(), id, Some("one")).unwrap();
        assert_eq!(shown(document.store()), 1);
        set_annotation_color(document.store_mut(), id, [0.0, 0.5, 0.0]).unwrap();
        let (_, ops) = appearance(document.store(), id);
        assert!(ops.contains(&Op::SetFillRgb([0.0, 0.5, 0.0])), "{ops:?}");
        assert!(ops.contains(&Op::SetFont(FontSelection { name: Name::from(REGULAR_FONT), size: 10.0 })));
    }

    #[test]
    fn test_kinds_not_drawn_here_keep_their_appearance() {
        let mut store = Store::new(Limits::default());
        let link = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Subtype"), name(b"Link")),
            (Name::from(b"Rect"), numbers(&[0.0, 0.0, 10.0, 10.0])),
        ])));
        assert!(!update_appearance(&mut store, link).unwrap());
        assert!(store.get(link).unwrap().as_dict().unwrap().get(b"AP").is_none());
    }

    #[test]
    fn test_stamp_label_splits_the_name_into_capital_words() {
        assert_eq!(stamp_label("NotApproved"), "NOT APPROVED");
    }
}
