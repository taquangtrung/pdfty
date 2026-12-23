//! Form fields filled, with the appearance streams that show their new
//! values, and forms flattened into page content.
//!
//! [`set_field_value`] sets a text, choice, check box or radio field and
//! draws each of its widgets again from the field's default appearance
//! (`/DA`). [`flatten_form`] draws every widget's appearance into its
//! page and takes the form away, leaving what the fields showed as plain
//! content.

use std::collections::HashMap;

use crate::internal::content::font::{Code, Font};
use crate::internal::content::ops::{FontSelection, Op, OpReader, Point, Rectangle, Transform, write_ops};
use crate::internal::core::error::{Error, Result};
use crate::internal::core::model::{
    FLAG_COMB, FLAG_MULTILINE, FLAG_PASSWORD, FieldKind, FormField, OFF, Rect, StandardFont, acro_form, choice_options,
    encode_text, form_fields, on_states, pages, read_entry,
};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString, Stream};
use crate::internal::edit::paint::{color_op, number, wrap};
use crate::internal::edit::standard_text::StandardText;
use thiserror::Error;

// ========================================================================
// Constants
// ========================================================================

/// `/F` bits that keep a widget off the page.
const FLAG_HIDDEN: i64 = 1 << 1;
const FLAG_NO_VIEW: i64 = 1 << 5;
/// How far up the `/Parent` chain an inherited entry is looked for.
const MAX_DEPTH: usize = 64;
/// The font size a `/DA` of size 0 (auto) gets in a multiline field or a
/// list.
const AUTO_SIZE: f64 = 12.0;
/// Space between a field's border and its text, in points.
const PADDING: f64 = 2.0;
/// Helvetica's ascent and descent, in ems, for a font that gives none.
const ASCENT: f64 = 0.718;
const DESCENT: f64 = -0.207;
/// The distance between lines, in ems.
const LEADING: f64 = 1.15;
/// The color behind a chosen item of a list, as Acrobat draws it.
const CHOSEN: [f32; 3] = [0.6, 0.757, 0.843];
/// The ZapfDingbats character a check box shows, `4` (a check mark), and
/// a radio button, `l` (a dot); and how much of the box it fills.
const CHECK_MARK: &str = "4";
const RADIO_DOT: &str = "l";
const MARK_SHARE: f64 = 0.8;
/// Names given in appearance resources.
const DEFAULT_FONT: &[u8] = b"Helv";
const MARK_FONT: &[u8] = b"ZaDb";
const FLATTENED: &str = "PdftyFlat";
/// The marked content that holds a text field's text.
const TEXT_TAG: &[u8] = b"Tx";

// ========================================================================
// Data Structures
// ========================================================================

/// Why a field could not be set.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum FormError {
    /// No field has the name given.
    #[error("the form has no field named {0}")]
    NoSuchField(String),
    /// The field is a push button or a signature, which hold no value
    /// set this way.
    #[error("field {0} holds no value to set")]
    NotFillable(String),
    /// The value is not one of a check box's or radio button's states.
    #[error("field {field} has no state {state}")]
    NotAState {
        /// The field's name.
        field: String,
        /// The state asked for.
        state: String,
    },
    /// Reading or writing the document failed.
    #[error(transparent)]
    Pdf(#[from] Error),
}

/// The font a field's text is drawn in, with what measures and encodes it.
#[derive(Debug)]
struct FieldFont {
    ascent: f64,
    descent: f64,
    /// The font dictionary, or the reference to it, for the resources.
    entry: Object,
    metrics: FontMetrics,
    /// Its name in the resources.
    name: Name,
}

/// How a field font encodes and measures text.
#[derive(Debug)]
enum FontMetrics {
    /// A simple font from the form's resources: each character's one-byte
    /// code and each code's width, in ems.
    Simple {
        codes: HashMap<char, u8>,
        widths: Vec<f32>,
    },
    Standard(StandardText),
}

/// What `/DA` sets: a font, its size (0 for auto) and a color.
#[derive(Debug)]
struct DefaultAppearance {
    color: Option<Op>,
    font: Option<Name>,
    size: f64,
}

/// What a text or choice widget shows.
#[derive(Clone, Copy, Debug)]
enum Shown<'a> {
    /// One value: a text field's, or a combo box's choice.
    Line(&'a str),
    /// A list box's items, and which is chosen.
    List { chosen: Option<usize>, items: &'a [String] },
}

/// What placing a widget's text needs.
#[derive(Clone, Copy, Debug)]
struct Layout<'a> {
    /// `/Q`: 0 left, 1 centered, 2 right.
    alignment: i64,
    appearance: &'a DefaultAppearance,
    font: &'a FieldFont,
    frame: &'a WidgetFrame,
}

/// A widget's box and border, from its `/Rect`, `/MK` and `/BS`.
#[derive(Debug)]
struct WidgetFrame {
    background: Option<Vec<f64>>,
    border: Option<Vec<f64>>,
    border_width: f64,
    height: f64,
    width: f64,
}

// ========================================================================
// Filling
// ========================================================================

/// Sets the field named `name` to `value` and draws its widgets again.
///
/// A text field takes any text. A choice field takes a choice as shown or
/// as its export value, or other text if it is a combo box. A check box or
/// radio button takes one of its states, as [`FormField::options`] lists
/// them, or `Off`.
pub fn set_field_value(store: &mut Store, name: &str, value: &str) -> std::result::Result<(), FormError> {
    let fields = form_fields(store)?;
    let Some(field) = fields.into_iter().find(|field| field.name == name) else {
        return Err(FormError::NoSuchField(name.to_owned()));
    };
    match field.kind {
        FieldKind::Text => {
            set_entry(store, field.id, b"V", Object::String(encode_text(value)))?;
            for &widget in &field.widgets {
                draw_text_widget(store, &field, widget, &Shown::Line(value))?;
            }
        }
        FieldKind::ComboBox | FieldKind::ListBox => {
            let dict = store.get(field.id)?.as_dict()?.clone();
            let choices = choice_options(store, &dict)?;
            let (export, shown) = choices
                .iter()
                .find(|(export, shown)| export == value || shown == value)
                .cloned()
                .unwrap_or_else(|| (value.to_owned(), value.to_owned()));
            set_entry(store, field.id, b"V", Object::String(encode_text(&export)))?;
            let items: Vec<String> = choices.iter().map(|(_, shown)| shown.clone()).collect();
            let chosen = choices.iter().position(|(choice, _)| *choice == export);
            let shown = match field.kind {
                FieldKind::ComboBox => Shown::Line(&shown),
                _ => Shown::List { items: &items, chosen },
            };
            for &widget in &field.widgets {
                draw_text_widget(store, &field, widget, &shown)?;
            }
        }
        FieldKind::CheckBox | FieldKind::RadioButton => {
            if value.as_bytes() != OFF && !field.options.iter().any(|state| state == value) && !field.options.is_empty()
            {
                return Err(FormError::NotAState { field: field.name, state: value.to_owned() });
            }
            set_entry(store, field.id, b"V", Object::Name(Name::from(value.as_bytes())))?;
            for &widget in &field.widgets {
                set_button_state(store, &field, widget, value)?;
            }
        }
        FieldKind::PushButton | FieldKind::Signature => return Err(FormError::NotFillable(field.name)),
    }
    Ok(())
}

/// Turns a button widget to `state` if it has it, else off, giving it an
/// appearance of check mark or dot if it has none.
fn set_button_state(store: &mut Store, field: &FormField, widget: ObjectId, state: &str) -> Result<()> {
    let mut dict = store.get(widget)?.as_dict()?.clone();
    let states = on_states(store, &dict)?;
    let shown = if states.iter().any(|on| on.as_bytes() == state.as_bytes()) {
        Name::from(state.as_bytes())
    } else if states.is_empty() && state.as_bytes() != OFF {
        // No appearance to choose from: draw one for the state.
        let frame = WidgetFrame::read(store, &dict)?;
        let mark = if field.kind == FieldKind::RadioButton { RADIO_DOT } else { CHECK_MARK };
        let on = draw_mark(store, &frame, mark);
        let off = form_stream(store, &frame, &frame.background_ops(), Dictionary::new());
        let normal = Dictionary::from_iter([
            (Name::from(state.as_bytes()), Object::Reference(on)),
            (Name::from(OFF), Object::Reference(off)),
        ]);
        dict.insert(b"AP", Object::Dictionary(Dictionary::from_iter([(Name::from(b"N"), Object::Dictionary(normal))])));
        Name::from(state.as_bytes())
    } else {
        Name::from(OFF)
    };
    dict.insert(b"AS", Object::Name(shown));
    store.update(widget, Object::Dictionary(dict));
    Ok(())
}

/// Draws a text, combo or list widget showing `shown`.
fn draw_text_widget(store: &mut Store, field: &FormField, widget: ObjectId, shown: &Shown<'_>) -> Result<()> {
    let mut dict = store.get(widget)?.as_dict()?.clone();
    let frame = WidgetFrame::read(store, &dict)?;
    let appearance = DefaultAppearance::read(store, widget)?;
    let font = FieldFont::find(store, appearance.font.as_ref())?;
    let layout = Layout {
        alignment: inherited_entry(store, widget, b"Q")?.and_then(|q| q.as_integer().ok()).unwrap_or(0),
        appearance: &appearance,
        font: &font,
        frame: &frame,
    };
    let mut ops = frame.background_ops();
    ops.extend([
        Op::BeginMarkedContent(Name::from(TEXT_TAG)),
        Op::SaveState,
        Op::AppendRectangle(rectangle(
            frame.border_width,
            frame.border_width,
            frame.width - 2.0 * frame.border_width,
            frame.height - 2.0 * frame.border_width,
        )),
        Op::ClipNonZero,
        Op::EndPath,
    ]);
    match *shown {
        Shown::List { items, chosen } => layout.list(&mut ops, items, chosen),
        Shown::Line(value) => {
            let value =
                if field.flags & FLAG_PASSWORD != 0 { "*".repeat(value.chars().count()) } else { value.to_owned() };
            let max_len = inherited_entry(store, widget, b"MaxLen")?.and_then(|len| len.as_integer().ok());
            let cells = max_len.and_then(|len| usize::try_from(len).ok()).filter(|&len| len > 0);
            if field.flags & FLAG_MULTILINE != 0 {
                layout.multiline(&mut ops, &value);
            } else if let Some(cells) = cells.filter(|_| field.flags & FLAG_COMB != 0) {
                layout.comb(&mut ops, &value, cells);
            } else {
                layout.single_line(&mut ops, &value);
            }
        }
    }
    ops.extend([Op::RestoreState, Op::EndMarkedContent]);
    let resources = Dictionary::from_iter([(
        Name::from(b"Font"),
        Object::Dictionary(Dictionary::from_iter([(font.name.clone(), font.entry.clone())])),
    )]);
    let appearance = form_stream(store, &frame, &ops, resources);
    dict.insert(b"AP", Object::Dictionary(Dictionary::from_iter([(Name::from(b"N"), Object::Reference(appearance))])));
    store.update(widget, Object::Dictionary(dict));
    Ok(())
}

// ========================================================================
// Layout
// ========================================================================

impl Layout<'_> {
    /// The font size `/DA` gives, or `auto` when it gives 0.
    fn size_or(&self, auto: f64) -> f64 {
        if self.appearance.size > 0.0 { self.appearance.size } else { auto }
    }

    /// Where text starts on a line, inside the border and padding.
    fn inset(&self) -> f64 {
        self.frame.border_width + PADDING
    }

    /// The width a line may take.
    fn room(&self) -> f64 {
        self.frame.width - 2.0 * self.inset()
    }

    /// One line, centered top to bottom, its size fitting the field when
    /// `/DA` asks for auto.
    fn single_line(&self, ops: &mut Vec<Op>, value: &str) {
        let fit_height = (self.frame.height - 2.0 * self.inset()) / (self.font.ascent - self.font.descent);
        let ems = self.font.width(value);
        let size = self.size_or(if ems > 0.0 { fit_height.min(self.room() / ems) } else { fit_height });
        let baseline = (self.frame.height - size * (self.font.ascent + self.font.descent)) / 2.0;
        let x = aligned(self.alignment, self.inset(), self.room(), ems * size);
        text_ops(ops, self.font, self.appearance, size, vec![(x, baseline, value.to_owned())]);
    }

    /// Lines wrapped to the field, from its top.
    fn multiline(&self, ops: &mut Vec<Op>, value: &str) {
        let size = self.size_or(AUTO_SIZE);
        let top = self.frame.height - self.inset() - size * self.font.ascent;
        let lines = wrap(value, self.room(), |line| self.font.width(line) * size)
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                let x = aligned(self.alignment, self.inset(), self.room(), self.font.width(&line) * size);
                (x, top - size * LEADING * f64_from(index), line)
            })
            .collect();
        text_ops(ops, self.font, self.appearance, size, lines);
    }

    /// Each character centered in its cell of `cells` across the field.
    fn comb(&self, ops: &mut Vec<Op>, value: &str, cells: usize) {
        let fit_height = (self.frame.height - 2.0 * self.inset()) / (self.font.ascent - self.font.descent);
        let size = self.size_or(fit_height);
        let baseline = (self.frame.height - size * (self.font.ascent + self.font.descent)) / 2.0;
        let cell = self.frame.width / f64_from(cells);
        let lines = value
            .chars()
            .take(cells)
            .enumerate()
            .map(|(index, ch)| {
                let ch = ch.to_string();
                (cell * f64_from(index) + (cell - self.font.width(&ch) * size) / 2.0, baseline, ch)
            })
            .collect();
        text_ops(ops, self.font, self.appearance, size, lines);
    }

    /// A list's items a line each from the top, the one at `chosen`
    /// marked.
    fn list(&self, ops: &mut Vec<Op>, items: &[String], chosen: Option<usize>) {
        let size = self.size_or(AUTO_SIZE);
        let line = size * LEADING;
        let top = self.frame.height - self.frame.border_width;
        if let Some(index) = chosen {
            let width = self.frame.width - 2.0 * self.frame.border_width;
            ops.extend([
                Op::SetFillRgb(CHOSEN),
                Op::AppendRectangle(rectangle(self.frame.border_width, top - line * f64_from(index + 1), width, line)),
                Op::FillNonZero,
            ]);
        }
        let baseline = |index: usize| top - line * f64_from(index) - size * self.font.ascent - (line - size) / 2.0;
        let lines =
            items.iter().enumerate().map(|(index, item)| (self.inset(), baseline(index), item.clone())).collect();
        text_ops(ops, self.font, self.appearance, size, lines);
    }
}

/// The text of a widget: each line at its place, in the field's font and
/// color.
fn text_ops(
    ops: &mut Vec<Op>,
    font: &FieldFont,
    appearance: &DefaultAppearance,
    size: f64,
    lines: Vec<(f64, f64, String)>,
) {
    if lines.is_empty() {
        return;
    }
    ops.push(Op::BeginText);
    ops.push(Op::SetFont(FontSelection { name: font.name.clone(), size: number(size) }));
    ops.extend(appearance.color.clone());
    let mut at = (0.0, 0.0);
    for (x, y, line) in lines {
        ops.push(Op::MoveText(Point { x: number(x - at.0), y: number(y - at.1) }));
        ops.push(Op::ShowText(font.encode(&line)));
        at = (x, y);
    }
    ops.push(Op::EndText);
}

/// A check mark or dot in ZapfDingbats, centered in the widget.
fn draw_mark(store: &mut Store, frame: &WidgetFrame, mark: &str) -> ObjectId {
    let font = StandardText::new(StandardFont::ZapfDingbats);
    let box_side = frame.width.min(frame.height) - 2.0 * frame.border_width;
    let ems = f64::from(font.width(mark));
    let size = box_side * MARK_SHARE / ems.max(1.0);
    let mut ops = frame.background_ops();
    ops.extend([
        Op::BeginText,
        Op::SetFont(FontSelection { name: Name::from(MARK_FONT), size: number(size) }),
        Op::SetFillGray(0.0),
        Op::MoveText(Point {
            x: number((frame.width - ems * size) / 2.0),
            y: number((frame.height - size * ASCENT) / 2.0),
        }),
        Op::ShowText(font.encode(mark)),
        Op::EndText,
    ]);
    let resources = Dictionary::from_iter([(
        Name::from(b"Font"),
        Object::Dictionary(Dictionary::from_iter([(Name::from(MARK_FONT), Object::Dictionary(font.dictionary()))])),
    )]);
    form_stream(store, frame, &ops, resources)
}

// ========================================================================
// Flattening
// ========================================================================

/// Draws each widget's appearance into its page as plain content and
/// removes the widgets and the form. Hidden widgets are removed without
/// being drawn. Returns how many widgets were drawn.
pub fn flatten_form(store: &mut Store) -> Result<usize> {
    let Some(_) = acro_form(store)? else { return Ok(0) };
    let mut drawn = 0;
    for page in pages(store)? {
        let Some(entries) = store.get_key(&page.dict, b"Annots")? else { continue };
        let Ok(entries) = entries.as_array() else { continue };
        let entries = entries.to_vec();
        let total = entries.len();
        let mut kept = Vec::with_capacity(entries.len());
        let mut ops = Vec::new();
        let mut xobjects = Dictionary::new();
        for entry in entries {
            let Some(dict) = read_entry_object(store, &entry)? else {
                kept.push(entry);
                continue;
            };
            if dict.get(b"Subtype").and_then(|subtype| subtype.as_name().ok()) != Some(b"Widget") {
                kept.push(entry);
                continue;
            }
            let flags = read_entry::<i64>(store, &dict, b"F")?.unwrap_or(0);
            if flags & (FLAG_HIDDEN | FLAG_NO_VIEW) != 0 {
                continue;
            }
            let (Some(rect), Some(appearance)) =
                (read_entry::<Rect>(store, &dict, b"Rect")?, shown_appearance(store, &dict)?)
            else {
                continue;
            };
            let Some(placement) = placement(store, appearance, rect)? else { continue };
            let name = Name::from(format!("{FLATTENED}{drawn}").into_bytes());
            xobjects.insert(name.clone(), Object::Reference(appearance));
            ops.extend([Op::SaveState, Op::ConcatMatrix(placement), Op::InvokeXObject(name), Op::RestoreState]);
            drawn += 1;
        }
        // Only widgets are dropped, and every widget drawn is dropped.
        if kept.len() == total {
            continue;
        }
        let mut dict = store.get(page.id)?.as_dict()?.clone();
        if kept.is_empty() {
            dict.remove(b"Annots");
        } else {
            dict.insert(b"Annots", Object::Array(kept));
        }
        if !ops.is_empty() {
            let mut resources: Dictionary = read_entry(store, &page.dict, b"Resources")?.unwrap_or_default();
            let mut page_xobjects: Dictionary = read_entry(store, &resources, b"XObject")?.unwrap_or_default();
            for (name, object) in xobjects.iter() {
                page_xobjects.insert(name.clone(), object.clone());
            }
            resources.insert(b"XObject", Object::Dictionary(page_xobjects));
            dict.insert(b"Resources", Object::Dictionary(resources));
            // The page's own content, saved and restored around, so what it
            // leaves set does not reach the widgets.
            let mut contents =
                vec![Object::Reference(store.insert(Object::Stream(Stream::new(Dictionary::new(), b"q\n".to_vec()))))];
            if let Some(entry) = dict.get(b"Contents") {
                // The array may itself be held by reference, and an array
                // inside an array is not valid content.
                match store.resolve(entry)?.as_array() {
                    Ok(streams) => contents.extend(streams.iter().cloned()),
                    Err(_) => contents.push(entry.clone()),
                }
            }
            let mut tail = b"Q\n".to_vec();
            tail.extend(write_ops(&ops));
            contents.push(Object::Reference(store.insert(Object::Stream(Stream::new(Dictionary::new(), tail)))));
            dict.insert(b"Contents", Object::Array(contents));
        }
        store.update(page.id, Object::Dictionary(dict));
    }
    let catalog_id = store.trailer().get(b"Root").and_then(Object::as_reference);
    if let Some(catalog_id) = catalog_id {
        let mut catalog = store.get(catalog_id)?.as_dict()?.clone();
        catalog.remove(b"AcroForm");
        store.update(catalog_id, Object::Dictionary(catalog));
    }
    Ok(drawn)
}

/// The appearance stream a widget shows: its normal appearance, or the
/// state of it `/AS` names.
fn shown_appearance(store: &Store, widget: &Dictionary) -> Result<Option<ObjectId>> {
    let Some(appearances) = read_entry::<Dictionary>(store, widget, b"AP")? else { return Ok(None) };
    let Some(normal) = appearances.get(b"N") else { return Ok(None) };
    let Some(id) = normal.as_reference() else {
        // A dictionary of states held directly.
        let Ok(states) = normal.as_dict() else { return Ok(None) };
        let state: Option<Name> = read_entry(store, widget, b"AS")?;
        return Ok(state.and_then(|state| states.get(state.as_bytes())?.as_reference()));
    };
    let object = store.get(id)?;
    if object.as_stream().is_ok() {
        return Ok(Some(id));
    }
    let Ok(states) = object.as_dict() else { return Ok(None) };
    let state: Option<Name> = read_entry(store, widget, b"AS")?;
    Ok(state.and_then(|state| states.get(state.as_bytes())?.as_reference()))
}

/// The matrix that puts an appearance's box, as its `/Matrix` turns it,
/// onto the widget's rectangle; `None` for an empty box.
fn placement(store: &Store, appearance: ObjectId, rect: Rect) -> Result<Option<Transform>> {
    let object = store.get(appearance)?;
    let Ok(stream) = object.as_stream() else { return Ok(None) };
    let Some(bbox) = read_entry::<Rect>(store, &stream.dict, b"BBox")? else { return Ok(None) };
    let matrix = read_entry::<Vec<f64>>(store, &stream.dict, b"Matrix")?
        .and_then(|numbers| <[f64; 6]>::try_from(numbers).ok())
        .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let corners = [[bbox.x0, bbox.y0], [bbox.x1, bbox.y0], [bbox.x0, bbox.y1], [bbox.x1, bbox.y1]]
        .map(|[x, y]| [matrix[0] * x + matrix[2] * y + matrix[4], matrix[1] * x + matrix[3] * y + matrix[5]]);
    let x0 = corners.iter().map(|point| point[0]).fold(f64::INFINITY, f64::min);
    let x1 = corners.iter().map(|point| point[0]).fold(f64::NEG_INFINITY, f64::max);
    let y0 = corners.iter().map(|point| point[1]).fold(f64::INFINITY, f64::min);
    let y1 = corners.iter().map(|point| point[1]).fold(f64::NEG_INFINITY, f64::max);
    if x1 - x0 <= 0.0 || y1 - y0 <= 0.0 {
        return Ok(None);
    }
    let (scale_x, scale_y) = ((rect.x1 - rect.x0) / (x1 - x0), (rect.y1 - rect.y0) / (y1 - y0));
    Ok(Some(Transform {
        a: number(scale_x),
        b: 0.0,
        c: 0.0,
        d: number(scale_y),
        e: number(rect.x0 - scale_x * x0),
        f: number(rect.y0 - scale_y * y0),
    }))
}

// ========================================================================
// WidgetFrame
// ========================================================================

impl WidgetFrame {
    fn read(store: &Store, widget: &Dictionary) -> Result<Self> {
        let rect: Rect = read_entry(store, widget, b"Rect")?.unwrap_or(Rect { x0: 0.0, x1: 0.0, y0: 0.0, y1: 0.0 });
        let characteristics: Dictionary = read_entry(store, widget, b"MK")?.unwrap_or_default();
        let background: Option<Vec<f64>> = read_entry(store, &characteristics, b"BG")?;
        let border: Option<Vec<f64>> = read_entry(store, &characteristics, b"BC")?;
        let style: Dictionary = read_entry(store, widget, b"BS")?.unwrap_or_default();
        let declared: Option<f64> = read_entry(store, &style, b"W")?;
        let has_border = border.as_ref().is_some_and(|border| !border.is_empty());
        let border_width = if has_border { declared.unwrap_or(1.0) } else { 0.0 };
        Ok(Self { background, border, border_width, height: rect.y1 - rect.y0, width: rect.x1 - rect.x0 })
    }

    /// The background and border, as `/MK` gives them.
    fn background_ops(&self) -> Vec<Op> {
        let mut ops = Vec::new();
        if let Some(fill) = self.background.as_deref().and_then(|color| color_op(color, false)) {
            ops.extend([fill, Op::AppendRectangle(rectangle(0.0, 0.0, self.width, self.height)), Op::FillNonZero]);
        }
        if self.border_width > 0.0
            && let Some(stroke) = self.border.as_deref().and_then(|color| color_op(color, true))
        {
            let half = self.border_width / 2.0;
            ops.extend([
                stroke,
                Op::SetLineWidth(number(self.border_width)),
                Op::AppendRectangle(rectangle(
                    half,
                    half,
                    self.width - self.border_width,
                    self.height - self.border_width,
                )),
                Op::Stroke,
            ]);
        }
        ops
    }
}

// ========================================================================
// DefaultAppearance
// ========================================================================

impl DefaultAppearance {
    /// The `/DA` of a widget, its field or the form.
    fn read(store: &Store, widget: ObjectId) -> Result<Self> {
        let mut entry = inherited_entry(store, widget, b"DA")?;
        if entry.is_none() {
            entry = match acro_form(store)? {
                Some(form) => form.get(b"DA").cloned(),
                None => None,
            };
        }
        let text = match entry {
            Some(entry) => match &*store.resolve(&entry)? {
                Object::String(text) => text.bytes.clone(),
                _ => bytes::Bytes::new(),
            },
            None => bytes::Bytes::new(),
        };
        let mut appearance = Self { color: None, font: None, size: 0.0 };
        for op in OpReader::new(&text, store.limits()).flatten() {
            match op {
                Op::SetFont(font) => {
                    appearance.size = f64::from(font.size.max(0.0));
                    appearance.font = Some(font.name);
                }
                Op::SetFillGray(_) | Op::SetFillRgb(_) | Op::SetFillCmyk(_) => appearance.color = Some(op),
                _ => {}
            }
        }
        Ok(appearance)
    }
}

// ========================================================================
// FieldFont
// ========================================================================

impl FieldFont {
    /// The font `/DA` names, from the form's `/DR`, if it is a simple font
    /// there; else Helvetica.
    fn find(store: &Store, name: Option<&Name>) -> Result<Self> {
        if let Some(name) = name
            && let Some(form) = acro_form(store)?
            && let Some(resources) = read_entry::<Dictionary>(store, &form, b"DR")?
            && let Some(fonts) = read_entry::<Dictionary>(store, &resources, b"Font")?
            && let Some(entry) = fonts.get(name.as_bytes())
            && let Some(dict) = read_entry_object(store, entry)?
            && dict.get(b"Subtype").and_then(|subtype| subtype.as_name().ok()) != Some(b"Type0")
            && let Ok(font) = Font::load(store, &dict)
        {
            let mut codes = HashMap::new();
            let mut widths = Vec::with_capacity(usize::from(u8::MAX) + 1);
            for byte in 0..=u8::MAX {
                let code = Code { len: 1, value: u32::from(byte) };
                widths.push(font.width(code));
                let mut chars = font.unicode(code).unwrap_or_default().chars();
                if let (Some(ch), None) = (chars.next(), chars.next()) {
                    codes.entry(ch).or_insert(byte);
                }
            }
            let descriptor: Dictionary = read_entry(store, &dict, b"FontDescriptor")?.unwrap_or_default();
            let metric = |key: &[u8], fallback: f64| -> Result<f64> {
                Ok(read_entry::<f64>(store, &descriptor, key)?
                    .filter(|value| *value != 0.0)
                    .map_or(fallback, |value| value / 1000.0))
            };
            return Ok(Self {
                ascent: metric(b"Ascent", ASCENT)?,
                descent: metric(b"Descent", DESCENT)?,
                entry: entry.clone(),
                metrics: FontMetrics::Simple { codes, widths },
                name: name.clone(),
            });
        }
        let font = StandardText::new(StandardFont::Helvetica);
        Ok(Self {
            ascent: ASCENT,
            descent: DESCENT,
            entry: Object::Dictionary(font.dictionary()),
            metrics: FontMetrics::Standard(font),
            name: Name::from(DEFAULT_FONT),
        })
    }

    /// The advance of `text`, in ems.
    fn width(&self, text: &str) -> f64 {
        match &self.metrics {
            FontMetrics::Simple { codes, widths } => text
                .chars()
                .filter_map(|ch| codes.get(&ch))
                .map(|&code| f64::from(widths.get(usize::from(code)).copied().unwrap_or(0.0)))
                .sum(),
            FontMetrics::Standard(font) => f64::from(font.width(text)),
        }
    }

    /// The string that shows `text`; a character the font cannot show is
    /// left out.
    fn encode(&self, text: &str) -> PdfString {
        match &self.metrics {
            FontMetrics::Simple { codes, .. } => {
                PdfString::literal(text.chars().filter_map(|ch| codes.get(&ch).copied()).collect::<Vec<u8>>())
            }
            FontMetrics::Standard(font) => font.encode(text),
        }
    }
}

// ========================================================================
// Helpers
// ========================================================================

/// Sets `key` of the dictionary `id`.
fn set_entry(store: &mut Store, id: ObjectId, key: &[u8], value: Object) -> Result<()> {
    let mut dict = store.get(id)?.as_dict()?.clone();
    dict.insert(key, value);
    store.update(id, Object::Dictionary(dict));
    Ok(())
}

/// The entry `key` of the dictionary `id` or of the nearest ancestor up
/// its `/Parent` chain that has it.
fn inherited_entry(store: &Store, id: ObjectId, key: &[u8]) -> Result<Option<Object>> {
    let mut current = Some(id);
    for _ in 0..MAX_DEPTH {
        let Some(id) = current else { break };
        let object = store.get(id)?;
        let Ok(dict) = object.as_dict() else { break };
        if let Some(value) = dict.get(key) {
            return Ok(Some(store.resolve(value)?.clone()));
        }
        current = dict.get(b"Parent").and_then(Object::as_reference);
    }
    Ok(None)
}

/// A dictionary, given directly or by reference.
fn read_entry_object(store: &Store, object: &Object) -> Result<Option<Dictionary>> {
    Ok(store.resolve(object)?.as_dict().ok().cloned())
}

/// A form XObject the size of the widget, drawing `ops`.
fn form_stream(store: &mut Store, frame: &WidgetFrame, ops: &[Op], resources: Dictionary) -> ObjectId {
    let dict = Dictionary::from_iter([
        (Name::from(b"Type"), Object::Name(Name::from(b"XObject"))),
        (Name::from(b"Subtype"), Object::Name(Name::from(b"Form"))),
        (Name::from(b"BBox"), Object::Array([0.0, 0.0, frame.width, frame.height].map(Object::Real).to_vec())),
        (Name::from(b"Resources"), Object::Dictionary(resources)),
    ]);
    store.insert(Object::Stream(Stream::new(dict, write_ops(ops))))
}

/// Where a line of `width` starts in `room` from `inset`: `/Q` 0 is left,
/// 1 centered and 2 right.
fn aligned(alignment: i64, inset: f64, room: f64, width: f64) -> f64 {
    match alignment {
        1 => inset + (room - width) / 2.0,
        2 => inset + room - width,
        _ => inset,
    }
}

fn rectangle(x: f64, y: f64, width: f64, height: f64) -> Rectangle {
    Rectangle { height: number(height), width: number(width), x: number(x), y: number(y) }
}

fn f64_from(count: usize) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "a count of lines or cells in a field")]
    let count = count as f64;
    count
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::document::Document;
    use crate::internal::edit::builder::DocumentBuilder;

    use super::*;

    fn name(value: &[u8]) -> Object {
        Object::Name(Name::from(value))
    }

    fn text(value: &str) -> Object {
        Object::String(encode_text(value))
    }

    /// A page showing `Hello`, with one field named `field` over
    /// `[20 20 180 40]` that has `entries` too. Returns the field.
    fn page_with_field<const N: usize>(entries: [(&[u8], Object); N]) -> (Document, ObjectId) {
        let mut builder = DocumentBuilder::new();
        let font = builder.standard_font(StandardFont::Helvetica);
        builder.add_page(200.0, 200.0).text(font, 12.0, 20.0, 100.0, "Hello");
        let mut document = builder.finish().unwrap();
        let store = document.store_mut();
        let mut field = Dictionary::from_iter([
            (Name::from(b"T"), text("field")),
            (Name::from(b"Subtype"), name(b"Widget")),
            (Name::from(b"Rect"), Object::Array([20.0, 20.0, 180.0, 40.0].map(Object::Real).to_vec())),
        ]);
        for (key, value) in entries {
            field.insert(key, value);
        }
        let field = store.insert(Object::Dictionary(field));
        let fields = Object::Array(vec![Object::Reference(field)]);
        let page = pages(store).unwrap()[0].id;
        set_entry(store, page, b"Annots", fields.clone()).unwrap();
        let catalog = store.trailer().get(b"Root").and_then(Object::as_reference).unwrap();
        let form = Dictionary::from_iter([(Name::from(b"Fields"), fields)]);
        set_entry(store, catalog, b"AcroForm", Object::Dictionary(form)).unwrap();
        (document, field)
    }

    fn page_text(document: &Document) -> String {
        let page = document.page(0).unwrap().unwrap();
        document.page_text(&page).unwrap().plain_text()
    }

    /// The entry `key` of the dictionary `id`.
    fn entry(document: &Document, id: ObjectId, key: &[u8]) -> Option<Object> {
        document.store().get(id).unwrap().as_dict().unwrap().get(key).cloned()
    }

    #[test]
    fn test_flattened_text_joins_the_page_content_however_it_is_held() {
        // As the builder writes it, one stream; then an array; then an
        // array held by reference.
        for wrap in 0..3 {
            let (mut document, _) = page_with_field([(b"FT", name(b"Tx"))]);
            let page = document.page(0).unwrap().unwrap().id;
            let mut contents = entry(&document, page, b"Contents").unwrap();
            let store = document.store_mut();
            if wrap > 0 {
                contents = Object::Array(vec![contents]);
            }
            if wrap > 1 {
                contents = Object::Reference(store.insert(contents));
            }
            set_entry(store, page, b"Contents", contents).unwrap();
            set_field_value(store, "field", "Filled").unwrap();
            assert_eq!(flatten_form(store).unwrap(), 1);
            let shown = page_text(&document);
            assert!(shown.contains("Hello") && shown.contains("Filled"), "wrap {wrap}: {shown:?}");
            assert_eq!(form_fields(document.store()).unwrap(), Vec::new());
            assert_eq!(entry(&document, page, b"Annots"), None);
        }
    }

    #[test]
    fn test_flattening_removes_a_hidden_widget_undrawn() {
        let (mut document, _) = page_with_field([(b"FT", name(b"Tx")), (b"F", Object::Integer(FLAG_HIDDEN))]);
        set_field_value(document.store_mut(), "field", "Secret").unwrap();
        assert_eq!(flatten_form(document.store_mut()).unwrap(), 0);
        assert_eq!(page_text(&document).trim(), "Hello");
        let page = document.page(0).unwrap().unwrap().id;
        assert_eq!(entry(&document, page, b"Annots"), None);
    }

    #[test]
    fn test_combo_box_holds_the_export_value_and_shows_the_choice() {
        /// `/Ff` bit 18: the choice field is a combo box.
        const COMBO: i64 = 1 << 17;
        let choices = Object::Array(vec![Object::Array(vec![text("vn"), text("Vietnam")])]);
        let (mut document, field) =
            page_with_field([(b"FT", name(b"Ch")), (b"Ff", Object::Integer(COMBO)), (b"Opt", choices)]);
        set_field_value(document.store_mut(), "field", "Vietnam").unwrap();
        assert_eq!(entry(&document, field, b"V"), Some(text("vn")));
        flatten_form(document.store_mut()).unwrap();
        assert!(page_text(&document).contains("Vietnam"));
    }

    #[test]
    fn test_check_box_takes_only_its_own_states() {
        let (mut document, field) = page_with_field([(b"FT", name(b"Btn"))]);
        // With no appearance to choose from, one is drawn for the state.
        set_field_value(document.store_mut(), "field", "Yes").unwrap();
        assert_eq!(entry(&document, field, b"AS"), Some(name(b"Yes")));
        let refused = set_field_value(document.store_mut(), "field", "Maybe");
        assert!(matches!(refused, Err(FormError::NotAState { .. })), "{refused:?}");
        assert_eq!(entry(&document, field, b"V"), Some(name(b"Yes")));
        set_field_value(document.store_mut(), "field", "Off").unwrap();
        assert_eq!(entry(&document, field, b"AS"), Some(name(b"Off")));
    }
}
