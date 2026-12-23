//! The content stream interpreter.
//!
//! [`draw_page`] runs a page's content and calls a [`Device`] for each
//! thing it draws. It keeps the graphics state, builds paths, tracks clips
//! and runs form XObjects with their own resources. Reading is lenient: an
//! operator that cannot be run is reported to the store's warnings and
//! skipped, so one bad object never costs the rest of the page.

mod blending;
mod device;
mod image_cache;
mod optional;
mod path;
mod text;

use std::collections::HashMap;
use std::collections::HashSet;
use std::f32::consts::SQRT_2;
use std::ops::ControlFlow;
use std::sync::Arc;

use crate::internal::core::error::{Error, Result, Warning};
use crate::internal::core::error::{LimitExceeded, LimitKind};
use crate::internal::core::limits::Limits;
use crate::internal::core::model::{Page, decode_text};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, Stream};
use bytes::Bytes;

use crate::internal::content::color::{ColorSpace, Plane, PlaneInks, Rgba, SpotInks, page_spot_inks};
use crate::internal::content::font::Font;
use crate::internal::content::image::{ImageContext, RgbaImage, decode_image};
use crate::internal::content::ops::{
    Curve, DashPattern, InlineImage, MarkedContentProperties, Op, OpReader, PatternColor, Point, Rectangle, Transform,
};
use crate::internal::content::shading::{Shading, ShadingGeometry};
use crate::internal::content::stream::decode_stream;

use crate::internal::content::interp::blending::BlendScan;
#[cfg(feature = "render")]
use crate::internal::content::interp::blending::resources_overprint;
pub use crate::internal::content::interp::device::{
    BlendMode, ClipPath, Device, DrawImage, FillPath, FillRule, FillShading, Group, LineCap, LineJoin, MaskId,
    MaskKind, MaskStart, ShowGlyph, StrokePath, StrokeStyle, TileFill, TileGrid, TileStart,
};
use crate::internal::content::interp::image_cache::{ImageCache, ImageKey};
use crate::internal::content::interp::optional::OptionalContent;
pub use crate::internal::content::interp::path::{Path, PathElement};
use crate::internal::content::interp::text::{TextState, Type3Pass};

// ========================================================================
// Constants
// ========================================================================

/// How many operators run between checks of the cancel flag.
const CANCEL_CHECK_INTERVAL: u64 = 4096;

/// How many `q` may be open at once; later ones, and the `Q` that match
/// them, are ignored, so a stream of `q` cannot grow memory without bound.
const MAX_SAVED_STATES: usize = 4096;

/// `Tz` is a percentage.
const PERCENT: f32 = 100.0;

/// How far, in device pixels, an image's matrix may stray from upright and
/// one row a pixel and still count as both, for f32's rounding.
const UNSCALED_EPSILON: f32 = 1.0e-3;

/// Annotation `/F` flags that keep an annotation off the screen: Hidden
/// and NoView.
const ANNOTATION_HIDDEN: i64 = 1 << 1;
const ANNOTATION_NO_VIEW: i64 = 1 << 5;

/// The widest or tallest cell canvas a tiling pattern is drawn on, in
/// pixels; a larger cell is drawn at every tile instead.
const MAX_TILE_SIDE: u16 = 4096;

/// Device pixels a fill meant to cover every canvas reaches out to, past
/// the largest canvas side on either side of the origin.
const DEVICE_REACH: f32 = 65536.0;

/// The most cell pixels one fill may paste, over all its copies; past it
/// the cell is drawn at every tile instead.
const MAX_TILE_PASTE_PIXELS: f32 = 64.0 * 1024.0 * 1024.0;

/// The most copies of a cell one fill may cover, so that tile indexes
/// stay small integers.
const MAX_TILE_COPIES: f32 = 16.0 * 1024.0 * 1024.0;

/// How many half line widths past its path a pattern stroke's box
/// reaches, at most, for miter joins.
const MAX_MITER_REACH: f32 = 10.0;

/// The `/PatternType` of a shading pattern.
const SHADING_PATTERN: i64 = 2;

/// The `/PatternType` of a tiling pattern.
const TILING_PATTERN: i64 = 1;

/// The `/PaintType` of a tiling pattern whose cell has no color of its own.
const UNCOLORED: i64 = 2;

/// The most tiles one fill may draw a pattern cell into.
const MAX_PATTERN_TILES: f32 = 4096.0;

// ========================================================================
// Data Structures
// ========================================================================

/// Runs content streams against a device.
struct Interpreter<'a, D> {
    /// Which forms' contents blend, as transparency groups ask.
    blends: BlendScan,
    /// Which canvas drawing goes to: 0 for the page, then one number for
    /// every mask or tile canvas begun.
    canvas: usize,
    /// How many canvases have been begun.
    canvases: usize,
    /// Clips pushed to the device and not yet popped.
    clips: usize,
    /// Bytes decoded for this page so far: its streams, images and
    /// shadings, counted against the limits' budget for a page.
    decoded_bytes: u64,
    /// Images whose data did not decode, which would only fail again: a
    /// damaged one may take all the work an image is allowed.
    damaged_images: HashSet<ObjectId>,
    device: &'a mut D,
    /// Fonts loaded on this page, by object.
    fonts: HashMap<ObjectId, Arc<Font>>,
    /// How many glyphs the device was shown.
    glyphs_shown: u64,
    /// The form XObjects being run, innermost last, to stop cycles.
    forms: Vec<ObjectId>,
    /// How many open marked content sequences hide what they hold.
    hidden: usize,
    /// The bytes of RGBA held in `images`.
    image_bytes: usize,
    /// Shadings read, by object, so one drawn again is not read again: a
    /// mesh's tessellation costs far more than painting it.
    /// The shadings read so far, by object and the plane drawn on.
    shadings: HashMap<(ObjectId, Option<Plane>), Option<Arc<Shading>>>,
    shading_bytes: usize,
    /// The images the document keeps for all its pages.
    image_cache: Arc<ImageCache>,
    /// Images decoded on this page, to draw again without decoding.
    images: HashMap<ImageKey, Arc<RgbaImage>>,
    /// `q` operators past [`MAX_SAVED_STATES`], whose `Q` are ignored.
    ignored_saves: usize,
    /// DeviceCMYK as the document means it.
    cmyk: ColorSpace,
    /// The spot inks the page names, which its color spaces may mix as.
    inks: SpotInks,
    /// The start of the current line of text.
    line_matrix: Transform,
    /// The open `BMC` and `BDC` sequences, innermost last.
    marked: Vec<MarkedContent>,
    /// Soft masks rendered on this page, to use again.
    masks: HashMap<MaskKey, MaskId>,
    operators: u64,
    /// The layers the default configuration turns off.
    optional: OptionalContent,
    /// The page drawn.
    page: ObjectId,
    path: Path,
    /// The default space of the content running, which pattern matrices
    /// map from: the page's, or the form's.
    pattern_base: Transform,
    /// The rule of a `W` or `W*` waiting for the next painting operator.
    pending_clip: Option<FillRule>,
    /// The plane colors are drawn on, if the page is drawn as two.
    plane: Option<Plane>,
    /// The resource dictionaries in scope, innermost last.
    resources: Vec<Arc<Dictionary>>,
    saved: Vec<SavedState>,
    /// The states saved below the innermost form being run, which a `Q`
    /// in the form leaves alone, as an unmatched `Q` on a page is ignored.
    saved_floor: usize,
    state: GraphicsState,
    /// Whether the device asked to stop the page.
    stopped: bool,
    store: &'a Store,
    /// Glyphs shown in a clipping text mode since `BT`, in device space.
    text_clip: Option<Path>,
    text_matrix: Transform,
    /// Tiling patterns whose cells showed a device that takes only glyphs
    /// none.
    textless_cells: HashSet<ObjectId>,
    /// How many Type 3 glyphs are running, whose images are drawn
    /// unfitted to the pixel grid.
    type3_glyphs: usize,
    /// The paint the innermost Type 3 glyph runs for.
    type3_pass: Type3Pass,
    /// Whether the innermost Type 3 glyph is `d1`, painting shape only.
    type3_uncolored: bool,
}

/// The parts of the graphics state the interpreter keeps.
#[derive(Clone, Debug)]
struct GraphicsState {
    blend: BlendMode,
    /// Inside an uncolored pattern's cell, which paints only in the color
    /// the pattern was given: color operators there change nothing.
    color_locked: bool,
    ctm: Transform,
    fill: PaintColor,
    fill_alpha: f32,
    overprint: Overprint,
    stroke: PaintColor,
    stroke_alpha: f32,
    stroke_style: StrokeStyle,
    soft_mask: Option<MaskId>,
    text: TextState,
}

/// The graphics state's overprint settings: `/op`, `/OP` and `/OPM`.
#[derive(Clone, Copy, Debug, Default)]
struct Overprint {
    fill: bool,
    /// Overprint mode 1: a DeviceCMYK color's zero inks leave what lies
    /// below them.
    keeps_zeros: bool,
    stroke: bool,
}

/// A color with the space it is in.
#[derive(Clone, Debug)]
struct PaintColor {
    components: Vec<f32>,
    /// The pattern's resource entry, in a Pattern color space: found when
    /// the color is set, as a Type 3 glyph may paint with it under other
    /// resources. Null when the resources lack it, so nothing paints.
    pattern: Option<Arc<Object>>,
    space: ColorSpace,
}

/// A graphics state saved by `q`, with the clips that were open then.
#[derive(Clone, Debug)]
struct SavedState {
    clips: usize,
    state: GraphicsState,
}

/// What a rendered soft mask depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct MaskKey {
    /// The backdrop color, as bits.
    backdrop: [u32; 3],
    /// The canvas it was rendered for.
    canvas: usize,
    /// The current transformation matrix, as bits.
    ctm: [u32; 6],
    /// The mask's group.
    group: ObjectId,
    luminosity: bool,
}

/// A tiling pattern ready to draw.
struct Tiling<'a> {
    /// The cell's box, in pattern space.
    bbox: Rectangle,
    /// The cell's dictionary, without its `/Matrix`.
    cell: &'a Dictionary,
    id: Option<ObjectId>,
    /// `/XStep` and `/YStep`, positive.
    step: [f32; 2],
    /// The color an uncolored cell paints in.
    tint: Option<&'a PaintColor>,
    /// From pattern space to device space.
    to_device: Transform,
}

impl Tiling<'_> {
    /// The device pixels the cell's box touches, rounded out to whole
    /// pixels: the top left corner and the bottom right one.
    fn pixel_box(&self) -> (Point, Point) {
        let Rectangle { height, width, x, y } = self.bbox;
        let corners = rect_corners((Point { x, y }, Point { x: x + width, y: y + height }))
            .map(|corner| self.to_device.apply(corner));
        let low = |pick: fn(&Point) -> f32| corners.iter().map(pick).fold(f32::INFINITY, f32::min).floor();
        let high = |pick: fn(&Point) -> f32| corners.iter().map(pick).fold(f32::NEG_INFINITY, f32::max).ceil();
        (Point { x: low(|p| p.x), y: low(|p| p.y) }, Point { x: high(|p| p.x), y: high(|p| p.y) })
    }

    /// The device offset from the cell as drawn to the copy `columns` and
    /// `rows` steps away.
    fn copy_offset(&self, column: i32, row: i32) -> Point {
        #[expect(clippy::cast_precision_loss, reason = "tile indexes are small")]
        let (column, row) = (column as f32, row as f32);
        let [across, down] = self.steps();
        Point { x: column * across.x + row * down.x, y: column * across.y + row * down.y }
    }

    /// The device offset from one copy to the next, along the pattern's
    /// horizontal axis and then its vertical one.
    fn steps(&self) -> [Point; 2] {
        let ([x_step, y_step], to_device) = (self.step, self.to_device);
        [
            Point { x: x_step * to_device.a, y: x_step * to_device.b },
            Point { x: y_step * to_device.c, y: y_step * to_device.d },
        ]
    }
}

/// An open marked-content sequence.
#[derive(Clone, Debug)]
struct MarkedContent {
    /// The text its glyphs stand for, from `/ActualText`, if it gives one.
    actual_text: Option<ActualText>,
    /// Whether it hides what it holds, as a hidden layer does.
    hides: bool,
    /// Its `/MCID`, if its properties give one.
    mcid: Option<u32>,
}

/// The `/ActualText` of a marked-content sequence: the first glyph shown
/// inside it stands for all of it.
#[derive(Clone, Debug)]
struct ActualText {
    /// Whether a glyph has stood for the text yet.
    given: bool,
    text: String,
}

/// How a path is painted.
#[derive(Clone, Copy, Debug)]
struct Painting {
    fill: Option<FillRule>,
    stroke: bool,
}

// ========================================================================
// Drawing
// ========================================================================

/// Draws `page` on `device`. `transform` maps default user space, the
/// space of the page's boxes, to device space.
///
/// Fails only when the operator limit is hit, the caller cancels, the data
/// cannot be read, or, in strict mode, on the first problem found. Returns
/// [`ControlFlow::Break`] when the device stopped the page.
pub fn draw_page(
    store: &Store,
    page: &Page,
    transform: Transform,
    device: &mut impl Device,
) -> Result<ControlFlow<()>> {
    draw_page_on(store, page, transform, device, None)
}

/// Whether `page` overprints, which a renderer simulates by drawing the
/// page once on each [`Plane`]: not where its group blends in a space
/// other than CMYK. A group or resources that cannot be read count as
/// absent. A page whose group blends in CMYK but does not overprint blends
/// in RGB: its colors are already those a press prints, and inks printed
/// over each other come closer to their product than to a sum.
#[cfg(feature = "render")]
pub(crate) fn page_overprints(store: &Store, page: &Page) -> Result<bool> {
    let read = || -> Result<bool> {
        if let Some(Ok(group)) = store.get_key(&page.dict, b"Group")?.as_deref().map(Object::as_dict)
            && group_blends_in_cmyk(store, group)? == Some(false)
        {
            return Ok(false);
        }
        let resources = store.get_key(&page.dict, b"Resources")?;
        let Some(Ok(resources)) = resources.as_deref().map(Object::as_dict) else { return Ok(false) };
        let depth = usize::try_from(store.limits().max_form_depth).unwrap_or(usize::MAX);
        resources_overprint(store, resources, depth, &mut HashSet::new())
    };
    match read() {
        Err(error) if is_fatal(&error) => Err(error),
        read => Ok(read.unwrap_or(false)),
    }
}

/// Whether transparency group `group` blends in CMYK, if it names the
/// space it blends in.
fn group_blends_in_cmyk(store: &Store, group: &Dictionary) -> Result<Option<bool>> {
    let Some(space) = store.get_key(group, b"CS")? else { return Ok(None) };
    Ok(Some(ColorSpace::from_object(store, &space)?.is_some_and(|space| space.is_cmyk())))
}

/// Draws `page` as [`draw_page`] does, every color as drawn on `plane`
/// if given: see [`Plane`].
pub(crate) fn draw_page_on(
    store: &Store,
    page: &Page,
    transform: Transform,
    device: &mut impl Device,
    plane: Option<Plane>,
) -> Result<ControlFlow<()>> {
    let resources = match store.get_key(&page.dict, b"Resources")? {
        Some(resources) => resources.as_dict().cloned().unwrap_or_default(),
        None => Dictionary::new(),
    };
    let optional = match OptionalContent::read(store) {
        Ok(optional) => optional,
        Err(error) if is_fatal(&error) => return Err(error),
        // A damaged configuration shows every layer.
        Err(_) => OptionalContent::default(),
    };
    let mut interpreter = Interpreter {
        blends: BlendScan::default(),
        canvas: 0,
        canvases: 0,
        clips: 0,
        damaged_images: HashSet::new(),
        decoded_bytes: 0,
        device,
        fonts: HashMap::new(),
        glyphs_shown: 0,
        forms: Vec::new(),
        hidden: 0,
        ignored_saves: 0,
        image_bytes: 0,
        shadings: HashMap::new(),
        shading_bytes: 0,
        image_cache: store.shared(),
        images: HashMap::new(),
        cmyk: ColorSpace::cmyk_of(store)?,
        inks: page_spot_inks(store, &resources),
        line_matrix: Transform::IDENTITY,
        marked: Vec::new(),
        masks: HashMap::new(),
        operators: 0,
        optional,
        page: page.id,
        path: Path::default(),
        pattern_base: transform,
        pending_clip: None,
        plane,
        resources: vec![Arc::new(resources)],
        saved: Vec::new(),
        saved_floor: 0,
        state: GraphicsState::new(transform),
        stopped: false,
        store,
        text_clip: None,
        text_matrix: Transform::IDENTITY,
        textless_cells: HashSet::new(),
        type3_glyphs: 0,
        type3_pass: Type3Pass::Fill,
        type3_uncolored: false,
    };
    let data = page_contents(store, &page.dict)?;
    interpreter.account_decoded(data.len())?;
    let result = interpreter.run_content(&data).and_then(|()| {
        interpreter.pop_clips_to(0);
        interpreter.draw_annotations(&page.dict, transform)
    });
    interpreter.pop_clips_to(0);
    match result {
        // A stop unwinds as a cancel does; only the device knows it is not one.
        Err(Error::Cancelled) if interpreter.stopped => Ok(ControlFlow::Break(())),
        result => result.map(|()| ControlFlow::Continue(())),
    }
}

/// The page's content streams, decoded and joined. A stream that cannot
/// be decoded is reported and left out.
fn page_contents(store: &Store, page: &Dictionary) -> Result<Vec<u8>> {
    let Some(contents) = store.get_key(page, b"Contents")? else { return Ok(Vec::new()) };
    let parts: Vec<Object> = match &*contents {
        Object::Array(items) => items.clone(),
        single => vec![single.clone()],
    };
    let mut data = Vec::new();
    for part in &parts {
        let part = store.resolve(part)?;
        let decoded = match part.as_stream() {
            Ok(stream) => decode_stream(store, stream),
            Err(error) => Err(error),
        };
        match decoded {
            Ok(decoded) => {
                data.extend_from_slice(&decoded);
                // Streams split anywhere between tokens, never inside one.
                data.push(b'\n');
            }
            Err(error) if is_fatal(&error) => return Err(error),
            Err(error) => store.report(Warning::Content(error.to_string()))?,
        }
    }
    Ok(data)
}

/// Whether an error must stop the page instead of being reported.
pub(crate) fn is_fatal(error: &Error) -> bool {
    match error {
        Error::Cancelled | Error::Io(_) | Error::Strict(_) => true,
        Error::Limit(exceeded) => exceeded.kind == LimitKind::Operators,
        // The rest fail one operator, which the page skips.
        Error::Encryption(_)
        | Error::Filter(_)
        | Error::Image(_)
        | Error::MissingObject(_)
        | Error::PageEdit(_)
        | Error::Syntax(_)
        | Error::UnexpectedEof(_)
        | Error::WouldInvalidateSignatures
        | Error::WrongType(_)
        | Error::Xref(_) => false,
    }
}

// ========================================================================
// Interpreter
// ========================================================================

impl<D: Device> Interpreter<'_, D> {
    // --------------------------------------------------------------------
    // Running
    // --------------------------------------------------------------------

    fn run_content(&mut self, data: &[u8]) -> Result<()> {
        let marked = self.marked.len();
        let result = self.run_operators(data);
        // A stream ends the marked content it left open.
        while self.marked.len() > marked {
            self.end_marked_content();
        }
        result
    }

    fn run_operators(&mut self, data: &[u8]) -> Result<()> {
        let limits = self.store.limits();
        for op in OpReader::new(data, limits) {
            if self.stopped {
                return Err(Error::Cancelled);
            }
            self.operators += 1;
            if self.operators > limits.max_operators {
                let exceeded = LimitExceeded { kind: LimitKind::Operators, limit: limits.max_operators };
                return Err(Error::Limit(exceeded));
            }
            if self.operators.is_multiple_of(CANCEL_CHECK_INTERVAL) {
                limits.check_cancelled()?;
            }
            let result = op.and_then(|op| self.run_op(op));
            match result {
                Ok(()) => {}
                Err(error) if is_fatal(&error) => return Err(error),
                Err(error) => self.warn(error.to_string())?,
            }
        }
        if self.stopped {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    /// Notes a device's answer to a painting call: a break stops the page
    /// once the operator running now has closed what it opened.
    fn note_flow(&mut self, flow: ControlFlow<()>) {
        self.stopped |= flow.is_break();
    }

    fn warn(&self, message: String) -> Result<()> {
        self.store.report(Warning::Content(message))
    }

    /// Counts `bytes` decoded for this page, and fails once the page has
    /// decoded more than its budget.
    fn account_decoded(&mut self, bytes: usize) -> Result<()> {
        self.decoded_bytes = self.decoded_bytes.saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
        self.check_decoded()
    }

    /// Fails once the page has decoded more than its budget, so that what
    /// comes after decodes nothing.
    fn check_decoded(&self) -> Result<()> {
        Limits::check(LimitKind::PageDecodedSize, self.decoded_bytes, self.store.limits().max_page_decoded_bytes)
    }

    fn run_op(&mut self, op: Op) -> Result<()> {
        if self.state.color_locked && sets_color(&op) {
            return Ok(());
        }
        match op {
            // Graphics state.
            Op::SaveState => self.save_state(),
            Op::RestoreState => self.restore_state(),
            Op::ConcatMatrix(matrix) => self.state.ctm = matrix.then(self.state.ctm),
            Op::SetLineWidth(width) => self.state.stroke_style.width = width.abs(),
            Op::SetLineCap(style) => self.state.stroke_style.cap = LineCap::from_operand(style),
            Op::SetLineJoin(style) => self.state.stroke_style.join = LineJoin::from_operand(style),
            Op::SetMiterLimit(limit) => self.state.stroke_style.miter_limit = limit,
            Op::SetDash(dash) => self.state.stroke_style.dash = dash,
            Op::SetGraphicsState(name) => self.apply_ext_g_state(name.as_bytes())?,
            // Path construction.
            Op::MoveTo(point) => self.path.move_to(point),
            Op::LineTo(point) => self.path.line_to(point),
            Op::CurveTo(curve) => self.path.curve_to(curve),
            Op::CurveToStartReplicated(curve) => self.path.curve_from_current(curve.control, curve.end),
            Op::CurveToEndReplicated(curve) => {
                self.path.curve_to(Curve { control1: curve.control, control2: curve.end, end: curve.end });
            }
            Op::ClosePath => self.path.close(),
            Op::AppendRectangle(rect) => self.path.rectangle(rect),
            // Path painting.
            Op::Stroke => self.paint(Painting { fill: None, stroke: true })?,
            Op::CloseStroke => {
                self.path.close();
                self.paint(Painting { fill: None, stroke: true })?;
            }
            Op::FillNonZero | Op::FillNonZeroLegacy => self.paint(Painting { fill: Some(FillRule::NonZero), stroke: false })?,
            Op::FillEvenOdd => self.paint(Painting { fill: Some(FillRule::EvenOdd), stroke: false })?,
            Op::FillStrokeNonZero => self.paint(Painting { fill: Some(FillRule::NonZero), stroke: true })?,
            Op::FillStrokeEvenOdd => self.paint(Painting { fill: Some(FillRule::EvenOdd), stroke: true })?,
            Op::CloseFillStrokeNonZero => {
                self.path.close();
                self.paint(Painting { fill: Some(FillRule::NonZero), stroke: true })?;
            }
            Op::CloseFillStrokeEvenOdd => {
                self.path.close();
                self.paint(Painting { fill: Some(FillRule::EvenOdd), stroke: true })?;
            }
            Op::EndPath => self.paint(Painting { fill: None, stroke: false })?,
            Op::ClipNonZero => self.pending_clip = Some(FillRule::NonZero),
            Op::ClipEvenOdd => self.pending_clip = Some(FillRule::EvenOdd),
            // Color.
            Op::SetFillColorSpace(name) => self.set_fill_color_space(name.as_bytes())?,
            Op::SetStrokeColorSpace(name) => self.set_stroke_color_space(name.as_bytes())?,
            Op::SetFillColor(components) => self.state.fill.components = components,
            Op::SetStrokeColor(components) => self.state.stroke.components = components,
            Op::SetFillColorN(PatternColor { components, pattern }) => {
                self.state.fill.components = components;
                self.state.fill.pattern = self.pattern_entry(pattern)?;
            }
            Op::SetStrokeColorN(PatternColor { components, pattern }) => {
                self.state.stroke.components = components;
                self.state.stroke.pattern = self.pattern_entry(pattern)?;
            }
            Op::SetFillGray(gray) => self.state.fill = self.device_color(ColorSpace::DeviceGray, &[gray])?,
            Op::SetStrokeGray(gray) => self.state.stroke = self.device_color(ColorSpace::DeviceGray, &[gray])?,
            Op::SetFillRgb(rgb) => self.state.fill = self.device_color(ColorSpace::DeviceRgb, &rgb)?,
            Op::SetStrokeRgb(rgb) => self.state.stroke = self.device_color(ColorSpace::DeviceRgb, &rgb)?,
            Op::SetFillCmyk(cmyk) => self.state.fill = self.device_color(ColorSpace::DeviceCmyk, &cmyk)?,
            Op::SetStrokeCmyk(cmyk) => self.state.stroke = self.device_color(ColorSpace::DeviceCmyk, &cmyk)?,
            // External objects.
            Op::InvokeXObject(name) if self.hidden == 0 => self.invoke_xobject(name.as_bytes())?,
            // Text.
            Op::BeginText => self.begin_text(),
            Op::EndText => self.end_text(),
            Op::SetCharSpacing(spacing) => self.state.text.char_spacing = spacing,
            Op::SetWordSpacing(spacing) => self.state.text.word_spacing = spacing,
            Op::SetHorizontalScaling(scale) => self.state.text.horizontal_scaling = scale / PERCENT,
            Op::SetLeading(leading) => self.state.text.leading = leading,
            Op::SetTextRenderingMode(mode) => self.state.text.mode = mode,
            Op::SetTextRise(rise) => self.state.text.rise = rise,
            Op::SetFont(selection) => self.set_font(&selection)?,
            Op::MoveText(offset) => self.move_text(offset),
            Op::MoveTextSetLeading(offset) => self.move_text_set_leading(offset),
            Op::SetTextMatrix(matrix) => self.set_text_matrix(matrix),
            Op::NextLine => self.next_line(),
            Op::ShowText(string) => self.show_text(&string)?,
            Op::ShowTextAdjusted(pieces) => self.show_adjusted(&pieces)?,
            Op::NextLineShowText(string) => self.next_line_show_text(&string)?,
            Op::NextLineShowTextSpaced(spaced) => self.next_line_show_spaced(&spaced)?,
            Op::InlineImage(image) if self.hidden == 0 => self.draw_inline_image(&image)?,
            Op::PaintShading(name) if self.hidden == 0 => self.paint_shading(name.as_bytes())?,
            // Optional content.
            Op::BeginMarkedContent(_) => {
                self.marked.push(MarkedContent { actual_text: None, hides: false, mcid: None });
            }
            Op::BeginMarkedContentWithProperties(properties) => self.begin_marked_content(&properties)?,
            Op::EndMarkedContent => self.end_marked_content(),
            // Type 3 glyph metrics.
            Op::SetGlyphWidthAndBox(_) => self.lock_type3_uncolored(),
            Op::SetGlyphWidth(_)
            // Hidden by optional content.
            | Op::InlineImage(_)
            | Op::InvokeXObject(_)
            | Op::PaintShading(_)
            // Nothing to draw.
            | Op::BeginCompatibility
            | Op::EndCompatibility
            | Op::MarkPoint(_)
            | Op::MarkPointWithProperties(_)
            | Op::SetColorRenderingIntent(_)
            | Op::SetFlatness(_)
            | Op::Unknown(_) => {}
        }
        Ok(())
    }

    // --------------------------------------------------------------------
    // Graphics state
    // --------------------------------------------------------------------

    fn save_state(&mut self) {
        // A form's own saved state can take the count past the cap.
        if self.saved.len() >= MAX_SAVED_STATES {
            self.ignored_saves += 1;
            return;
        }
        self.saved.push(SavedState { clips: self.clips, state: self.state.clone() });
    }

    /// An unmatched `Q` is ignored, as other readers do.
    fn restore_state(&mut self) {
        if self.ignored_saves > 0 {
            self.ignored_saves -= 1;
            return;
        }
        if self.saved.len() <= self.saved_floor {
            return;
        }
        if let Some(saved) = self.saved.pop() {
            self.pop_clips_to(saved.clips);
            self.state = saved.state;
        }
    }

    /// Restores states until `depth` are saved, as at the end of a form.
    fn restore_to(&mut self, depth: usize) {
        self.ignored_saves = 0;
        while self.saved.len() > depth {
            self.restore_state();
        }
    }

    fn pop_clips_to(&mut self, clips: usize) {
        while self.clips > clips {
            self.device.pop_clip();
            self.clips -= 1;
        }
    }

    /// Applies the entries of a `/ExtGState` dictionary that this
    /// interpreter draws.
    fn apply_ext_g_state(&mut self, name: &[u8]) -> Result<()> {
        let Some(object) = self.resource(b"ExtGState", name)? else {
            return self.warn(format!("no graphics state /{}", String::from_utf8_lossy(name)));
        };
        let dict = object.as_dict()?;
        let store = self.store;
        let number = |key: &[u8]| -> Result<Option<f32>> {
            #[expect(clippy::cast_possible_truncation, reason = "graphics state parameters are f32")]
            Ok(store.get_key(dict, key)?.and_then(|value| value.as_number().ok()).map(|value| value as f32))
        };
        let style = &mut self.state.stroke_style;
        if let Some(width) = number(b"LW")? {
            style.width = width.abs();
        }
        if let Some(cap) = number(b"LC")? {
            #[expect(clippy::cast_possible_truncation, reason = "a small style number")]
            let cap = LineCap::from_operand(cap as i32);
            style.cap = cap;
        }
        if let Some(join) = number(b"LJ")? {
            #[expect(clippy::cast_possible_truncation, reason = "a small style number")]
            let join = LineJoin::from_operand(join as i32);
            style.join = join;
        }
        if let Some(limit) = number(b"ML")? {
            style.miter_limit = limit;
        }
        if let Some(dash) = store.get_key(dict, b"D")? {
            style.dash = read_dash(store, &dash)?.unwrap_or(DashPattern { array: Vec::new(), phase: 0.0 });
        }
        if let Some(alpha) = number(b"CA")? {
            self.state.stroke_alpha = alpha.clamp(0.0, 1.0);
        }
        if let Some(alpha) = number(b"ca")? {
            self.state.fill_alpha = alpha.clamp(0.0, 1.0);
        }
        let flag = |key: &[u8]| -> Result<Option<bool>> {
            Ok(store
                .get_key(dict, key)?
                .and_then(|value| if let Object::Boolean(flag) = *value { Some(flag) } else { None }))
        };
        let overprint = &mut self.state.overprint;
        if let Some(stroke) = flag(b"OP")? {
            overprint.stroke = stroke;
            // `/op` follows `/OP` unless the state sets it too.
            overprint.fill = stroke;
        }
        if let Some(fill) = flag(b"op")? {
            overprint.fill = fill;
        }
        if let Some(mode) = store.get_key(dict, b"OPM")?.and_then(|mode| mode.as_integer().ok()) {
            overprint.keeps_zeros = mode == 1;
        }
        if let Some(blend) = store.get_key(dict, b"BM")? {
            self.state.blend = read_blend(&blend);
        }
        match dict.get(b"SMask") {
            Some(Object::Name(_)) => self.state.soft_mask = None,
            Some(mask) => {
                let mask = Object::clone(&*store.resolve(mask)?);
                if let Ok(mask) = mask.as_dict() {
                    self.state.soft_mask = self.render_soft_mask(mask)?;
                }
            }
            None => {}
        }
        Ok(())
    }

    /// Draws a soft mask dictionary's group into a mask, in the current
    /// space, with a fresh graphics state.
    fn render_soft_mask(&mut self, mask: &Dictionary) -> Result<Option<MaskId>> {
        if !self.device.supports_masks() {
            return Ok(None);
        }
        let store = self.store;
        let Some(group_entry) = mask.get(b"G") else { return Ok(None) };
        let group = store.resolve(group_entry)?;
        let Ok(group) = group.as_stream() else { return Ok(None) };
        let kind = match store.get_key(mask, b"S")?.as_deref().and_then(|kind| kind.as_name().ok()) {
            Some(b"Alpha") => MaskKind::Alpha,
            Some(_) | None => MaskKind::Luminosity,
        };
        let backdrop = self.mask_backdrop(mask, &group.dict)?;
        // The same group, placed the same way on the same canvas, makes the
        // same mask: a page that sets one state for many objects renders it
        // once.
        let ctm = self.state.ctm;
        let key = group_entry.as_reference().map(|group| MaskKey {
            backdrop: [backdrop.r, backdrop.g, backdrop.b].map(f32::to_bits),
            canvas: self.canvas,
            ctm: [ctm.a, ctm.b, ctm.c, ctm.d, ctm.e, ctm.f].map(f32::to_bits),
            group,
            luminosity: kind == MaskKind::Luminosity,
        });
        if let Some(&id) = key.as_ref().and_then(|key| self.masks.get(key))
            && self.device.reuses_mask(id)
        {
            return Ok(Some(id));
        }
        let area = self.group_area(&group.dict)?;
        let outer_canvas = self.enter_canvas();
        self.device.begin_mask(&MaskStart { area, backdrop, kind });
        let fresh = GraphicsState::new(ctm);
        let outer = std::mem::replace(&mut self.state, fresh);
        // A mask is drawn in its own colors, whatever plane holds the page.
        let outer_plane = self.plane.take();
        let drawn = self.run_form(group_entry.as_reference(), &group.dict, group);
        self.plane = outer_plane;
        self.state = outer;
        let id = self.device.end_mask();
        self.canvas = outer_canvas;
        drawn?;
        if let (Some(key), Some(id)) = (key, id) {
            self.masks.insert(key, id);
        }
        Ok(id)
    }

    /// Notes that drawing moves to a new canvas, and returns the canvas to
    /// go back to.
    fn enter_canvas(&mut self) -> usize {
        self.canvases += 1;
        std::mem::replace(&mut self.canvas, self.canvases)
    }

    /// The device box a form's `/BBox` covers, after its `/Matrix`.
    fn group_area(&self, form: &Dictionary) -> Result<Option<Rectangle>> {
        let Some(bbox) = self.store.get_key(form, b"BBox")?.and_then(|bbox| read_rect(&bbox)) else {
            return Ok(None);
        };
        let matrix = match self.store.get_key(form, b"Matrix")? {
            Some(matrix) => read_transform(&matrix).unwrap_or(Transform::IDENTITY),
            None => Transform::IDENTITY,
        };
        Ok(device_box(bbox, matrix.then(self.state.ctm)))
    }

    /// `/BC` in the group's color space, black by default.
    fn mask_backdrop(&self, mask: &Dictionary, group: &Dictionary) -> Result<Rgba> {
        let stated = self.store.get_key(mask, b"BC")?.and_then(|values| numbers(&values));
        let attributes = self.store.get_key(group, b"Group")?;
        let space = match attributes.as_deref().and_then(|attributes| attributes.as_dict().ok()) {
            Some(attributes) => match self.store.get_key(attributes, b"CS")? {
                Some(space) => ColorSpace::from_object_on_page(self.store, &space, &self.inks)?,
                None => None,
            },
            None => None,
        };
        let space = space.unwrap_or(match stated.as_ref().map(Vec::len) {
            Some(1) => ColorSpace::DeviceGray,
            Some(4) => self.cmyk.clone(),
            Some(_) | None => ColorSpace::DeviceRgb,
        });
        // Without /BC, every component is zero: black
        // in gray or RGB, but white in CMYK.
        let components = stated.unwrap_or_else(|| vec![0.0; space.components()]);
        let [r, g, b] = space.to_rgb(&components);
        Ok(Rgba { a: 1.0, b, g, r })
    }

    /// Starts a group around one painting operation when the state blends
    /// or masks it; returns whether one was pushed.
    fn begin_compositing(&mut self) -> bool {
        let state = &self.state;
        if state.blend == BlendMode::Normal && state.soft_mask.is_none() {
            return false;
        }
        self.device.push_group(&Group::new(1.0, state.blend, state.soft_mask, true));
        true
    }

    fn end_compositing(&mut self, pushed: bool) {
        if pushed {
            self.device.pop_group();
        }
    }

    // --------------------------------------------------------------------
    // Painting
    // --------------------------------------------------------------------

    /// Paints the current path, applies a pending clip, and starts a new
    /// path.
    fn paint(&mut self, painting: Painting) -> Result<()> {
        // Hidden content still clips.
        let painting = if self.hidden > 0 { Painting { fill: None, stroke: false } } else { painting };
        if !self.path.is_empty() && (painting.fill.is_some() || painting.stroke) {
            let pushed = self.begin_compositing();
            let painted = self.paint_path(painting);
            self.end_compositing(pushed);
            painted?;
        }
        if let Some(rule) = self.pending_clip.take() {
            // An empty clip path clips everything away.
            self.device.push_clip(&ClipPath { path: &self.path, rule, transform: self.state.ctm });
            self.clips += 1;
        }
        self.path.clear();
        Ok(())
    }

    /// Fills and strokes the current path.
    fn paint_path(&mut self, painting: Painting) -> Result<()> {
        let transform = self.state.ctm;
        if let Some(rule) = painting.fill {
            if let Some(pattern) = self.state.fill.pattern.clone() {
                self.fill_pattern(&pattern, rule)?;
            } else {
                let color = self.state.fill_rgba(self.plane);
                let flow = self.device.fill_path(&FillPath { color, path: &self.path, rule, transform });
                self.note_flow(flow);
            }
        }
        if painting.stroke {
            if let Some(pattern) = self.state.stroke.pattern.clone() {
                self.stroke_pattern(&pattern)?;
            } else {
                let color = self.state.stroke_rgba(self.plane);
                let style = &self.state.stroke_style;
                let flow = self.device.stroke_path(&StrokePath { color, path: &self.path, style, transform });
                self.note_flow(flow);
            }
        }
        Ok(())
    }

    /// Strokes the current path with the pattern `entry`: clipped to the
    /// stroke's outline, the pattern fills a box around it, with the stroke
    /// color's tint and alpha.
    fn stroke_pattern(&mut self, entry: &Object) -> Result<()> {
        let Some((low, high)) = self.path.bounds(Transform::IDENTITY) else { return Ok(()) };
        let ctm = self.state.ctm;
        let scale = (ctm.a * ctm.d - ctm.b * ctm.c).abs().sqrt();
        let style = &self.state.stroke_style;
        // A hairline is a device pixel wide.
        let width = if scale > 0.0 { style.width.max(1.0 / scale) } else { style.width };
        let reach = width / 2.0 * style.miter_limit.clamp(SQRT_2, MAX_MITER_REACH) + width;
        let color = self.state.stroke_rgba(self.plane);
        self.device.push_stroke_clip(&StrokePath { color, path: &self.path, style, transform: ctm });
        let mut cover = Path::default();
        cover.rectangle(Rectangle {
            height: high.y - low.y + 2.0 * reach,
            width: high.x - low.x + 2.0 * reach,
            x: low.x - reach,
            y: low.y - reach,
        });
        let path = std::mem::replace(&mut self.path, cover);
        let fill = std::mem::replace(&mut self.state.fill, self.state.stroke.clone());
        let fill_alpha = std::mem::replace(&mut self.state.fill_alpha, self.state.stroke_alpha);
        let filled = self.fill_pattern(entry, FillRule::NonZero);
        self.state.fill = fill;
        self.state.fill_alpha = fill_alpha;
        self.path = path;
        self.device.pop_clip();
        filled
    }

    /// The resource entry for the pattern `name` names, or null if the
    /// resources lack it.
    fn pattern_entry(&self, name: Option<Name>) -> Result<Option<Arc<Object>>> {
        let Some(name) = name else { return Ok(None) };
        if let Some(entry) = self.resource_entry(b"Pattern", name.as_bytes())? {
            return Ok(Some(Arc::new(entry)));
        }
        self.warn(format!("no pattern /{}", String::from_utf8_lossy(name.as_bytes())))?;
        Ok(Some(Arc::new(Object::Null)))
    }

    /// Fills the current path with the pattern resource `entry`.
    pub(super) fn fill_pattern(&mut self, entry: &Object, rule: FillRule) -> Result<()> {
        let pattern = self.store.resolve(entry)?;
        let dict = match &*pattern {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Integer(_)
            | Object::Name(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::String(_) => return Ok(()),
        };
        let kind = self.store.get_key(dict, b"PatternType")?.and_then(|kind| kind.as_integer().ok());
        if kind == Some(TILING_PATTERN) {
            let Object::Stream(stream) = &*pattern else { return Ok(()) };
            return self.fill_tiling(entry.as_reference(), stream, rule);
        }
        if kind != Some(SHADING_PATTERN) {
            return Ok(());
        }
        if !self.device.supports_shadings() {
            return Ok(());
        }
        let Some(shading) = dict.get(b"Shading").cloned() else { return Ok(()) };
        let Some(shading) = self.read_shading(&shading)? else {
            return self.warn("a shading of a kind not drawn yet".to_owned());
        };
        let matrix = match self.store.get_key(dict, b"Matrix")? {
            Some(matrix) => read_transform(&matrix).unwrap_or(Transform::IDENTITY),
            None => Transform::IDENTITY,
        };
        let alpha = self.state.fill_alpha;
        // The pattern fills inside its path's clip.
        if let Some(background) = shown_background(&shading, true) {
            let color = Rgba { a: alpha, ..background };
            let flow = self.device.fill_path(&FillPath { color, path: &self.path, rule, transform: self.state.ctm });
            self.note_flow(flow);
        }
        let transform = matrix.then(self.pattern_base);
        let clipped = self.push_shading_bbox(&shading, transform);
        let area = ClipPath { path: &self.path, rule, transform: self.state.ctm };
        let flow = self.device.fill_shading(&FillShading { alpha, area: Some(area), shading: &shading, transform });
        self.note_flow(flow);
        if clipped {
            self.device.pop_clip();
        }
        Ok(())
    }

    /// Fills the current path with a tiling pattern: clipped to the path,
    /// the cell runs once for every tile that the path's box touches.
    fn fill_tiling(&mut self, id: Option<ObjectId>, stream: &Stream, rule: FillRule) -> Result<()> {
        let store = self.store;
        let dict = &stream.dict;
        let number = |key: &[u8]| -> Result<Option<f32>> {
            #[expect(clippy::cast_possible_truncation, reason = "geometry is f32")]
            Ok(store.get_key(dict, key)?.and_then(|value| value.as_number().ok()).map(|value| value as f32))
        };
        let (Some(x_step), Some(y_step)) = (number(b"XStep")?, number(b"YStep")?) else { return Ok(()) };
        let Some(bbox) = store.get_key(dict, b"BBox")?.and_then(|bbox| read_rect(&bbox)) else { return Ok(()) };
        let matrix = match store.get_key(dict, b"Matrix")? {
            Some(matrix) => read_transform(&matrix).unwrap_or(Transform::IDENTITY),
            None => Transform::IDENTITY,
        };
        let to_device = matrix.then(self.pattern_base);
        let (Some(from_device), Some(area)) = (to_device.inverse(), self.path.bounds(self.state.ctm)) else {
            return Ok(());
        };
        let (low, high) = area;
        let filled = Rectangle { height: high.y - low.y, width: high.x - low.x, x: low.x, y: low.y };
        if x_step == 0.0 || y_step == 0.0 || !self.device.may_show(filled) {
            return Ok(());
        }
        let device = &self.device;
        let only_glyphs = !device.supports_paths()
            && !device.supports_outlines()
            && !device.supports_images()
            && !device.supports_shadings();
        if only_glyphs && id.is_some_and(|id| self.textless_cells.contains(&id)) {
            return Ok(());
        }
        let glyphs_before = self.glyphs_shown;
        let (x_step, y_step) = (x_step.abs(), y_step.abs());
        // The cell runs as a form with a fresh state; an uncolored cell
        // paints in the color the pattern was given.
        let mut cell = dict.clone();
        cell.remove(b"Matrix");
        let uncolored = store.get_key(dict, b"PaintType")?.and_then(|kind| kind.as_integer().ok()) == Some(UNCOLORED);
        let tint = uncolored.then(|| PaintColor::uncolored_tint(&self.state.fill));
        let tiling = Tiling { bbox, cell: &cell, id, step: [x_step, y_step], tint: tint.as_ref(), to_device };
        // The path's box in pattern space, and the tiles over it.
        let corners = rect_corners(area).map(|corner| from_device.apply(corner));
        let low = |pick: fn(&Point) -> f32| corners.iter().map(pick).fold(f32::INFINITY, f32::min);
        let high = |pick: fn(&Point) -> f32| corners.iter().map(pick).fold(f32::NEG_INFINITY, f32::max);
        let (left, right) = (bbox.x.min(bbox.x + bbox.width), bbox.x.max(bbox.x + bbox.width));
        let (bottom, top) = (bbox.y.min(bbox.y + bbox.height), bbox.y.max(bbox.y + bbox.height));
        let columns = [((low(|p| p.x) - right) / x_step).floor(), ((high(|p| p.x) - left) / x_step).ceil()];
        let rows = [((low(|p| p.y) - top) / y_step).floor(), ((high(|p| p.y) - bottom) / y_step).ceil()];
        let tiles = (columns[1] - columns[0] + 1.0) * (rows[1] - rows[0] + 1.0);
        if !tiles.is_finite() || tiles > MAX_TILE_COPIES {
            return self.warn("a tiling pattern with too many tiles".to_owned());
        }
        #[expect(clippy::cast_possible_truncation, reason = "whole numbers, capped above")]
        let grid = TileGrid { columns: columns.map(|column| column as i32), rows: rows.map(|row| row as i32) };
        if let Some(drawn) = self.fill_tile_canvas(&tiling, grid, tiles, stream, rule) {
            return drawn;
        }
        if tiles > MAX_PATTERN_TILES {
            return self.warn("a tiling pattern with too many tiles".to_owned());
        }

        // The cell runs at each tile.
        self.device.push_clip(&ClipPath { path: &self.path, rule, transform: self.state.ctm });
        let outer = std::mem::replace(&mut self.state, GraphicsState::new(to_device));
        let mut drawn = Ok(());
        // Over more than a step, copies of a cell drawn once are pasted,
        // each at a whole pixel truncated from where it falls; drawn in
        // place, each copy moves there too.
        let repeated = (high(|p| p.x) - low(|p| p.x)) / x_step > 1.0 || (high(|p| p.y) - low(|p| p.y)) / y_step > 1.0;
        let (corner, _) = tiling.pixel_box();
        'tiles: for row in grid.rows[0]..=grid.rows[1] {
            for column in grid.columns[0]..=grid.columns[1] {
                #[expect(clippy::cast_precision_loss, reason = "tile indexes are small")]
                let offset = Transform { e: column as f32 * x_step, f: row as f32 * y_step, ..Transform::IDENTITY };
                let mut to_tile = offset.then(to_device);
                if repeated {
                    let Point { x, y } = tiling.copy_offset(column, row);
                    let (x, y) = (corner.x + x, corner.y + y);
                    to_tile = to_tile.then(Transform { e: x.trunc() - x, f: y.trunc() - y, ..Transform::IDENTITY });
                }
                // Around a path smaller than the cell, most copies miss it.
                if device_box(bbox, to_tile).is_some_and(|copy| !touches(copy, filled) || !self.device.may_show(copy)) {
                    continue;
                }
                self.state = GraphicsState::for_cell(to_tile, &outer);
                if let Some(tint) = &tint {
                    self.state.fill = tint.clone();
                    self.state.stroke = tint.clone();
                    self.state.color_locked = true;
                }
                drawn = self.run_form(id, &cell, stream);
                if drawn.is_err() {
                    break 'tiles;
                }
                if only_glyphs && self.glyphs_shown == glyphs_before {
                    self.textless_cells.extend(id);
                    break 'tiles;
                }
            }
        }
        self.state = outer;
        self.device.pop_clip();
        drawn
    }

    /// Draws a tiling pattern's cell once, at device resolution, on a
    /// canvas covering the pixels its box touches, and fills the path with
    /// copies of it at every tile of `grid`, `tiles` many. `None` when the
    /// device cannot, or the cell does not suit: too large a canvas, or
    /// more pixels to paste than drawing in place would cost.
    fn fill_tile_canvas(
        &mut self,
        tiling: &Tiling<'_>,
        grid: TileGrid,
        tiles: f32,
        stream: &Stream,
        rule: FillRule,
    ) -> Option<Result<()>> {
        let to_device = tiling.to_device;
        let (Point { x: left, y: top }, Point { x: right, y: bottom }) = tiling.pixel_box();
        let side = |pixels: f32| -> Option<u16> {
            let pixels = pixels.max(1.0);
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked to fit")]
            (pixels.is_finite() && pixels <= f32::from(MAX_TILE_SIDE)).then_some(pixels as u16)
        };
        let width = side(right - left)?;
        let height = side(bottom - top)?;
        let cell_pixels = f32::from(width) * f32::from(height);
        // A cell larger than what it fills costs less drawn in place, once
        // per tile it touches, than painted whole and pasted.
        let (low, high) = self.path.bounds(self.state.ctm)?;
        if cell_pixels > (high.x - low.x) * (high.y - low.y) || cell_pixels * tiles > MAX_TILE_PASTE_PIXELS {
            return None;
        }
        let start = TileStart { height, width };
        let to_canvas = to_device.then(Transform { e: -left, f: -top, ..Transform::IDENTITY });
        let outer_canvas = self.enter_canvas();
        if !self.device.begin_tile(&start) {
            self.canvas = outer_canvas;
            return None;
        }
        let cell = GraphicsState::for_cell(to_canvas, &self.state);
        let outer = std::mem::replace(&mut self.state, cell);
        if let Some(tint) = tiling.tint {
            self.state.fill = tint.clone();
            self.state.stroke = tint.clone();
            self.state.color_locked = true;
        }
        let drawn = self.run_form(tiling.id, tiling.cell, stream);
        self.state = outer;
        self.canvas = outer_canvas;
        let area = ClipPath { path: &self.path, rule, transform: self.state.ctm };
        let origin = Point { x: left, y: top };
        let flow = self.device.end_tile(&TileFill { area, grid, origin, steps: tiling.steps() });
        self.note_flow(flow);
        Some(drawn)
    }

    /// `sh`: paints a shading over everything inside the clip.
    fn paint_shading(&mut self, name: &[u8]) -> Result<()> {
        if !self.device.supports_shadings() {
            return Ok(());
        }
        let Some(shading) = self.resource_entry(b"Shading", name)? else {
            return self.warn(format!("no shading /{}", String::from_utf8_lossy(name)));
        };
        let Some(shading) = self.read_shading(&shading)? else {
            return self.warn("a shading of a kind not drawn yet".to_owned());
        };
        let fill =
            FillShading { alpha: self.state.fill_alpha, area: None, shading: &shading, transform: self.state.ctm };
        let pushed = self.begin_compositing();
        // A background is painted under `sh` too, past the shading's own
        // box, though the standard leaves it to patterns, so pages draw the
        // way common viewers draw them.
        if let Some(background) = shown_background(&shading, self.clips > 0) {
            let mut everywhere = Path::default();
            everywhere.rectangle(Rectangle {
                height: 2.0 * DEVICE_REACH,
                width: 2.0 * DEVICE_REACH,
                x: -DEVICE_REACH,
                y: -DEVICE_REACH,
            });
            let color = Rgba { a: self.state.fill_alpha, ..background };
            let cover = FillPath { color, path: &everywhere, rule: FillRule::NonZero, transform: Transform::IDENTITY };
            let flow = self.device.fill_path(&cover);
            self.note_flow(flow);
        }
        let clipped = self.push_shading_bbox(&shading, self.state.ctm);
        let flow = self.device.fill_shading(&fill);
        self.note_flow(flow);
        if clipped {
            self.device.pop_clip();
        }
        self.end_compositing(pushed);
        Ok(())
    }

    // --------------------------------------------------------------------
    // Resources
    // --------------------------------------------------------------------

    /// The resource `name` of `category`, such as `/XObject`, from the
    /// innermost resources in scope.
    fn resource(&self, category: &[u8], name: &[u8]) -> Result<Option<Arc<Object>>> {
        let Some(resources) = self.resources.last() else { return Ok(None) };
        let Some(entries) = self.store.get_key(resources, category)? else { return Ok(None) };
        let Ok(entries) = entries.as_dict() else { return Ok(None) };
        let Some(entry) = self.store.get_key(entries, name)? else { return Ok(None) };
        Ok(Some(Arc::new(Object::clone(&entry))))
    }

    /// The shading `entry` gives, read once per object.
    fn read_shading(&mut self, entry: &Object) -> Result<Option<Arc<Shading>>> {
        let id = entry.as_reference().map(|id| (id, self.plane));
        if let Some(shading) = id.and_then(|id| self.shadings.get(&id)) {
            return Ok(shading.clone());
        }
        self.check_decoded()?;
        let shading = Shading::read(self.store, entry, &self.inks)?;
        let shading = match self.plane {
            Some(plane) => shading.map(|shading| shading.on_plane(plane)),
            None => shading,
        }
        .map(Arc::new);
        let bytes = shading.as_deref().map_or(0, Shading::approximate_bytes);
        self.account_decoded(bytes)?;
        let Some(id) = id else { return Ok(shading) };
        let budget = usize::try_from(self.store.limits().max_cached_shading_bytes).unwrap_or(usize::MAX);
        if self.shading_bytes + bytes <= budget {
            self.shading_bytes += bytes;
            self.shadings.insert(id, shading.clone());
        }
        Ok(shading)
    }

    /// The entry `name` of `category` in the innermost resources, as
    /// written: a reference stays a reference, so callers can key caches
    /// and cycle checks on it.
    fn resource_entry(&self, category: &[u8], name: &[u8]) -> Result<Option<Object>> {
        let Some(resources) = self.resources.last() else { return Ok(None) };
        let Some(entries) = self.store.get_key(resources, category)? else { return Ok(None) };
        Ok(entries.as_dict().ok().and_then(|entries| entries.get(name)).cloned())
    }

    fn color_space(&self, name: &[u8]) -> Result<Option<ColorSpace>> {
        if let Some(space) = ColorSpace::from_device_name(name) {
            return self.device_space(space).map(Some);
        }
        let space = match self.resource(b"ColorSpace", name)? {
            Some(object) => ColorSpace::from_object_on_page(self.store, &object, &self.inks)?,
            None => None,
        };
        if space.is_none() {
            self.warn(format!("cannot read color space /{}", String::from_utf8_lossy(name)))?;
        }
        Ok(space)
    }

    /// What device space `space` stands for here: the resources' default
    /// for it, if they have one with as many components, or DeviceCMYK as
    /// the document means it.
    fn device_space(&self, space: ColorSpace) -> Result<ColorSpace> {
        let default: &[u8] = match space {
            ColorSpace::DeviceCmyk => b"DefaultCMYK",
            ColorSpace::DeviceGray => b"DefaultGray",
            ColorSpace::DeviceRgb => b"DefaultRGB",
            ColorSpace::Icc(_)
            | ColorSpace::Indexed(_)
            | ColorSpace::Lab(_)
            | ColorSpace::Pattern(_)
            | ColorSpace::Tinted(_) => return Ok(space),
        };
        let read = || match self.resource(b"ColorSpace", default)? {
            Some(object) => ColorSpace::from_object(self.store, &object),
            None => Ok(None),
        };
        match read() {
            Ok(Some(stated)) if stated.components() == space.components() => return Ok(stated),
            Err(error) if is_fatal(&error) => return Err(error),
            // A default that does not read leaves the device space.
            Ok(_) | Err(_) => {}
        }
        Ok(if space.is_cmyk() { self.cmyk.clone() } else { space })
    }

    /// `g`, `rg`, `k` and their stroking kin: `components` in the device
    /// space with as many.
    fn device_color(&self, space: ColorSpace, components: &[f32]) -> Result<PaintColor> {
        Ok(PaintColor::device(self.device_space(space)?, components))
    }

    /// `cs`.
    fn set_fill_color_space(&mut self, name: &[u8]) -> Result<()> {
        if let Some(space) = self.color_space(name)? {
            self.state.fill = PaintColor::new(space);
        }
        Ok(())
    }

    /// `CS`.
    fn set_stroke_color_space(&mut self, name: &[u8]) -> Result<()> {
        if let Some(space) = self.color_space(name)? {
            self.state.stroke = PaintColor::new(space);
        }
        Ok(())
    }

    /// Clips to a shading's `/BBox`, through `transform` from shading
    /// space, if it has one; whether a clip was pushed. The
    /// clip is the device pixels the transformed box touches, not the box.
    fn push_shading_bbox(&mut self, shading: &Shading, transform: Transform) -> bool {
        let Some(bbox) = shading.bbox else { return false };
        let low = Point { x: bbox.x, y: bbox.y };
        let high = Point { x: bbox.x + bbox.width, y: bbox.y + bbox.height };
        let corners = rect_corners((low, high)).map(|corner| transform.apply(corner));
        let extreme = |pick: fn(&Point) -> f32, toward: fn(f32, f32) -> f32, from: f32| {
            corners.iter().map(pick).fold(from, toward)
        };
        let (left, top) = (extreme(|p| p.x, f32::min, f32::INFINITY), extreme(|p| p.y, f32::min, f32::INFINITY));
        let (right, bottom) =
            (extreme(|p| p.x, f32::max, f32::NEG_INFINITY), extreme(|p| p.y, f32::max, f32::NEG_INFINITY));
        let (left, top, right, bottom) = (left.floor(), top.floor(), right.ceil(), bottom.ceil());
        let mut clip = Path::default();
        clip.rectangle(Rectangle { height: bottom - top, width: right - left, x: left, y: top });
        self.device.push_clip(&ClipPath { path: &clip, rule: FillRule::NonZero, transform: Transform::IDENTITY });
        true
    }

    // --------------------------------------------------------------------
    // Optional content
    // --------------------------------------------------------------------

    /// `BDC`: an `/OC` sequence hides what it holds while the group or
    /// membership it names is off.
    fn begin_marked_content(&mut self, properties: &MarkedContentProperties) -> Result<()> {
        let entry = match &properties.properties {
            Object::Name(name) => self.resource_entry(b"Properties", name.as_bytes())?,
            other => Some(other.clone()),
        };
        let hides = match &entry {
            Some(entry) if properties.tag.as_bytes() == b"OC" && !self.optional.is_all_on() => {
                !self.optional.is_visible(self.store, entry)?
            }
            Some(_) | None => false,
        };
        let resolved = entry.as_ref().map(|entry| self.store.resolve(entry)).transpose()?;
        let dict = resolved.as_ref().and_then(|resolved| resolved.as_dict().ok());
        let property = |key: &[u8]| dict.and_then(|dict| dict.get(key)).map(|value| self.store.resolve(value));
        let mcid = property(b"MCID")
            .transpose()?
            .and_then(|mcid| mcid.as_integer().ok())
            .and_then(|mcid| u32::try_from(mcid).ok());
        let actual_text = property(b"ActualText")
            .transpose()?
            .and_then(|text| match &*text {
                Object::String(text) => Some(decode_text(&text.bytes)),
                _ => None,
            })
            .map(|text| ActualText { given: false, text });
        self.marked.push(MarkedContent { actual_text, hides, mcid });
        self.hidden += usize::from(hides);
        Ok(())
    }

    /// `EMC`; an unmatched one is ignored.
    fn end_marked_content(&mut self) {
        if self.marked.pop().is_some_and(|marked| marked.hides) {
            self.hidden -= 1;
        }
    }

    /// The `/MCID` of the innermost open marked content that has one.
    fn current_mcid(&self) -> Option<u32> {
        self.marked.iter().rev().find_map(|marked| marked.mcid)
    }

    /// Whether an object with an `/OC` entry in `dict` is shown.
    fn is_shown(&self, dict: &Dictionary) -> Result<bool> {
        match dict.get(b"OC") {
            Some(entry) => self.optional.is_visible(self.store, entry),
            None => Ok(true),
        }
    }

    // --------------------------------------------------------------------
    // Annotations
    // --------------------------------------------------------------------

    /// Draws the normal appearance of every visible annotation, over the
    /// page content.
    fn draw_annotations(&mut self, page: &Dictionary, transform: Transform) -> Result<()> {
        let Some(annotations) = self.store.get_key(page, b"Annots")? else { return Ok(()) };
        for annotation in annotations.as_array().unwrap_or_default() {
            match self.draw_annotation(annotation, transform) {
                Ok(()) => {}
                Err(error) if is_fatal(&error) => return Err(error),
                Err(error) => self.warn(error.to_string())?,
            }
        }
        Ok(())
    }

    /// Draws one annotation's appearance: its form's box, after the form's
    /// matrix, is scaled and moved onto the annotation's `/Rect`.
    fn draw_annotation(&mut self, annotation: &Object, transform: Transform) -> Result<()> {
        let store = self.store;
        let annotation = store.resolve(annotation)?;
        let Ok(dict) = annotation.as_dict() else { return Ok(()) };
        let flags = store.get_key(dict, b"F")?.and_then(|flags| flags.as_integer().ok()).unwrap_or(0);
        if flags & (ANNOTATION_HIDDEN | ANNOTATION_NO_VIEW) != 0 || !self.is_shown(dict)? {
            return Ok(());
        }
        let Some(appearances) = store.get_key(dict, b"AP")? else { return Ok(()) };
        let Ok(appearances) = appearances.as_dict() else { return Ok(()) };
        let Some(normal) = appearances.get(b"N") else { return Ok(()) };
        // `/N` is the form itself, or forms by state, chosen by `/AS`.
        let mut entry = normal.clone();
        if let Object::Dictionary(states) = &*store.resolve(normal)? {
            let state = store.get_key(dict, b"AS")?;
            let Some(chosen) =
                state.as_deref().and_then(|state| state.as_name().ok()).and_then(|state| states.get(state))
            else {
                return Ok(());
            };
            entry = chosen.clone();
        }
        let form = store.resolve(&entry)?;
        let Ok(stream) = form.as_stream() else { return Ok(()) };
        let rect = store.get_key(dict, b"Rect")?.and_then(|rect| read_rect(&rect));
        let bbox = store.get_key(&stream.dict, b"BBox")?.and_then(|bbox| read_rect(&bbox));
        let (Some(rect), Some(bbox)) = (rect, bbox) else { return Ok(()) };
        let matrix = match store.get_key(&stream.dict, b"Matrix")? {
            Some(matrix) => read_transform(&matrix).unwrap_or(Transform::IDENTITY),
            None => Transform::IDENTITY,
        };
        let mut outline = Path::default();
        outline.rectangle(bbox);
        let Some((low, high)) = outline.bounds(matrix) else { return Ok(()) };
        let (width, height) = (high.x - low.x, high.y - low.y);
        if width == 0.0 || height == 0.0 {
            return Ok(());
        }
        let (left, bottom) = (rect.x.min(rect.x + rect.width), rect.y.min(rect.y + rect.height));
        let scale_x = rect.width.abs() / width;
        let scale_y = rect.height.abs() / height;
        let onto_rect = Transform {
            a: scale_x,
            b: 0.0,
            c: 0.0,
            d: scale_y,
            e: left - low.x * scale_x,
            f: bottom - low.y * scale_y,
        };
        self.state = GraphicsState::new(onto_rect.then(transform));
        self.pattern_base = transform;
        self.run_form(entry.as_reference(), &stream.dict, stream)
    }

    // --------------------------------------------------------------------
    // XObjects
    // --------------------------------------------------------------------

    fn invoke_xobject(&mut self, name: &[u8]) -> Result<()> {
        let Some(entry) = self.resource_entry(b"XObject", name)? else {
            return self.warn(format!("no XObject /{}", String::from_utf8_lossy(name)));
        };
        let id = entry.as_reference();
        let object = self.store.resolve(&entry)?;
        let stream = object.as_stream()?;
        if !self.is_shown(&stream.dict)? {
            return Ok(());
        }
        let subtype = self.store.get_key(&stream.dict, b"Subtype")?;
        match subtype.as_deref().and_then(|subtype| subtype.as_name().ok()) {
            Some(b"Form") => self.run_form(id, &stream.dict, stream),
            Some(b"Image") => self.draw_image(id, &stream.dict, stream.data.clone()),
            Some(_) | None => Ok(()),
        }
    }

    fn draw_inline_image(&mut self, image: &InlineImage) -> Result<()> {
        self.draw_image(None, &image.dict, image.data.clone())
    }

    /// Decodes an image and paints it into the unit square of user space.
    /// An image XObject drawn again at the same size and color is decoded
    /// once: `id` keys the cache.
    fn draw_image(&mut self, id: Option<ObjectId>, dict: &Dictionary, data: Bytes) -> Result<()> {
        if !self.device.supports_images() {
            return Ok(());
        }
        let square = Rectangle { height: 1.0, width: 1.0, x: 0.0, y: 0.0 };
        if device_box(square, self.state.ctm).is_some_and(|area| !self.device.may_show(area)) {
            return Ok(());
        }
        let stencil =
            [b"ImageMask".as_slice(), b"IM"].iter().any(|key| matches!(dict.get(key), Some(Object::Boolean(true))));
        if stencil
            && self.device.supports_masks()
            && let Some(pattern) = self.state.fill.pattern.clone()
        {
            return self.fill_stencil_with_pattern(id, dict, data, &pattern);
        }
        // The fill alpha applies to the whole image, stencil or not.
        let fill = self.state.fill.rgba(1.0, self.plane);
        let image = self.decoded_image(id, dict, data, fill)?;
        let draw = DrawImage {
            alpha: self.state.fill_alpha,
            grid_fit: self.type3_glyphs == 0,
            image: &image,
            one_row_a_pixel: self.one_row_a_pixel(dict)?,
            placement: self.state.ctm,
            transform: self.unit_image_transform(&image),
        };
        // An image's own soft mask overrides the one in the state, as the
        // specification has it.
        let own_mask = self.store.get_key(dict, b"SMask")?.is_some_and(|mask| mask.as_stream().is_ok());
        let state_mask = if own_mask { self.state.soft_mask.take() } else { None };
        let pushed = self.begin_compositing();
        let flow = self.device.draw_image(&draw);
        self.note_flow(flow);
        self.end_compositing(pushed);
        if own_mask {
            self.state.soft_mask = state_mask;
        }
        Ok(())
    }

    /// Whether the image `dict` describes has each of its rows cover one
    /// device row at the current matrix, upright.
    fn one_row_a_pixel(&self, dict: &Dictionary) -> Result<bool> {
        let ctm = self.state.ctm;
        let Some(rows) = [b"Height".as_slice(), b"H"]
            .into_iter()
            .find_map(|key| dict.get(key))
            .map(|rows| self.store.resolve(rows))
            .transpose()?
            .and_then(|rows| rows.as_number().ok())
        else {
            return Ok(false);
        };
        #[expect(clippy::cast_possible_truncation, reason = "geometry is f32")]
        let rows = rows as f32;
        Ok(ctm.b.abs() <= UNSCALED_EPSILON
            && ctm.c.abs() <= UNSCALED_EPSILON
            && (ctm.d.abs() - rows).abs() <= UNSCALED_EPSILON)
    }

    /// Paints a stencil mask with a pattern: the stencil becomes an alpha
    /// mask, through which the pattern fills the unit square.
    fn fill_stencil_with_pattern(
        &mut self,
        id: Option<ObjectId>,
        dict: &Dictionary,
        data: Bytes,
        pattern: &Object,
    ) -> Result<()> {
        let white = Rgba { a: 1.0, b: 1.0, g: 1.0, r: 1.0 };
        let image = self.decoded_image(id, dict, data, white)?;
        let draw = DrawImage {
            alpha: 1.0,
            grid_fit: self.type3_glyphs == 0,
            image: &image,
            one_row_a_pixel: self.one_row_a_pixel(dict)?,
            placement: self.state.ctm,
            transform: self.unit_image_transform(&image),
        };
        let outer_canvas = self.enter_canvas();
        // The mask covers only the image, not the whole canvas.
        let area = device_box(Rectangle { height: 1.0, width: 1.0, x: 0.0, y: 0.0 }, self.state.ctm);
        self.device.begin_mask(&MaskStart { area, backdrop: white, kind: MaskKind::Alpha });
        let flow = self.device.draw_image(&draw);
        self.note_flow(flow);
        let mask = self.device.end_mask();
        self.canvas = outer_canvas;
        let pushed = self.begin_compositing();
        self.device.push_group(&Group::new(1.0, BlendMode::Normal, mask, false));
        let mut square = Path::default();
        square.rectangle(Rectangle { height: 1.0, width: 1.0, x: 0.0, y: 0.0 });
        let path = std::mem::replace(&mut self.path, square);
        let filled = self.fill_pattern(pattern, FillRule::NonZero);
        self.path = path;
        self.device.pop_group();
        self.end_compositing(pushed);
        filled
    }

    /// From an image's pixels to the unit square of user space.
    fn unit_image_transform(&self, image: &RgbaImage) -> Transform {
        #[expect(clippy::cast_precision_loss, reason = "image sides fit f32 exactly well past any limit")]
        let (width, height) = (image.width as f32, image.height as f32);
        let to_unit = Transform { a: 1.0 / width, b: 0.0, c: 0.0, d: -1.0 / height, e: 0.0, f: 1.0 };
        to_unit.then(self.state.ctm)
    }

    /// Decodes an image painted at the current size, a stencil in `fill`,
    /// through the cache.
    fn decoded_image(
        &mut self,
        id: Option<ObjectId>,
        dict: &Dictionary,
        data: Bytes,
        fill: Rgba,
    ) -> Result<Arc<RgbaImage>> {
        let space_of = |object: &Object| -> Result<Option<ColorSpace>> {
            match object.as_name() {
                Ok(name) => self.color_space(name),
                Err(_) => ColorSpace::from_object_on_page(self.store, object, &self.inks),
            }
        };
        // The unit square's sides in device pixels bound the pixels shown.
        let ctm = self.state.ctm;
        // A float past u32's range saturates, which is as good as no bound.
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "saturates; at least 1")]
        let pixels = |x: f32, y: f32| x.hypot(y).ceil().max(1.0) as u32;
        let shown = [pixels(ctm.a, ctm.b), pixels(ctm.c, ctm.d)];
        let plane = self.plane;
        let key = id.map(|id| ImageKey { fill: [fill.r, fill.g, fill.b].map(f32::to_bits), id, plane, shown });
        let cached = key.as_ref().and_then(|key| self.images.get(key)).cloned();
        let image = if let Some(image) = cached {
            image
        } else {
            self.check_decoded()?;
            if id.is_some_and(|id| self.damaged_images.contains(&id)) {
                return Err(Error::corrupt("an image", "it did not decode before"));
            }
            let most_kept = self.store.limits().max_cached_image_bytes;
            let image = if let Some(image) = key.and_then(|key| self.image_cache.get(self.page, key)) {
                image
            } else {
                let context = ImageContext { fill, plane, size: Some(shown), space_of: &space_of, store: self.store };
                let decoded = decode_image(&context, dict, data);
                if let (Err(Error::Filter(_)), Some(id)) = (&decoded, id) {
                    self.damaged_images.insert(id);
                }
                let image = Arc::new(decoded?);
                if let Some(key) = key {
                    self.image_cache.insert(self.page, key, &image, most_kept);
                }
                image
            };
            // Paid for even when the document kept it: what a page may show
            // does not hang on what was drawn before.
            self.account_decoded(image.data.len())?;
            let budget = usize::try_from(most_kept).unwrap_or(usize::MAX);
            if let Some(key) = key.filter(|_| self.image_bytes + image.data.len() <= budget) {
                self.image_bytes += image.data.len();
                self.images.insert(key, Arc::clone(&image));
            }
            image
        };
        Ok(image)
    }

    /// Runs a form XObject: its matrix, its bounding box as a clip, and its
    /// own resources, with the graphics state restored afterwards.
    fn run_form(&mut self, id: Option<ObjectId>, dict: &Dictionary, stream: &Stream) -> Result<()> {
        self.run_form_in(id, dict, stream, None)
    }

    /// Runs a form XObject whose patterns are placed by `pattern_base`, or
    /// by the form's own space, its `/Matrix` applied; a Type 3 glyph's go by the space around it.
    pub(super) fn run_form_in(
        &mut self,
        id: Option<ObjectId>,
        dict: &Dictionary,
        stream: &Stream,
        pattern_base: Option<Transform>,
    ) -> Result<()> {
        let max_depth = usize::try_from(self.store.limits().max_form_depth).unwrap_or(usize::MAX);
        if id.is_some_and(|id| self.forms.contains(&id)) || self.forms.len() >= max_depth {
            return self.warn("a form XObject draws itself or nests too deep".to_owned());
        }
        self.check_decoded()?;
        let data = decode_stream(self.store, stream)?;
        self.account_decoded(data.len())?;
        let matrix = match self.store.get_key(dict, b"Matrix")? {
            Some(matrix) => read_transform(&matrix).unwrap_or(Transform::IDENTITY),
            None => Transform::IDENTITY,
        };
        let bbox = self.store.get_key(dict, b"BBox")?.and_then(|bbox| read_rect(&bbox));
        let resources = match self.store.get_key(dict, b"Resources")? {
            Some(resources) => Arc::new(resources.as_dict().cloned().unwrap_or_default()),
            // A form without resources uses those of the page, as old files expect.
            None => Arc::clone(self.resources.last().unwrap_or(&Arc::new(Dictionary::new()))),
        };

        let depth = self.saved.len();
        self.saved.push(SavedState { clips: self.clips, state: self.state.clone() });
        self.state.ctm = matrix.then(self.state.ctm);
        // A transparency group composites as one: its alpha, blend mode and
        // soft mask apply to the whole, not to each thing it draws.
        let group = self.store.get_key(dict, b"Group")?;
        let group_dict = group.as_deref().and_then(|group| group.as_dict().ok());
        let isolated = match group_dict {
            Some(group) => matches!(self.store.get_key(group, b"I")?.as_deref(), Some(Object::Boolean(true))),
            None => false,
        };
        let state = &self.state;
        let composited = state.fill_alpha < 1.0 || state.blend != BlendMode::Normal || state.soft_mask.is_some();
        let blends =
            group.is_some() && self.blends.form_blends(self.store, id, &resources, max_depth - self.forms.len())?;
        // An isolated group whose contents blend is pushed even when it
        // composites plainly, or they would blend with the canvas below.
        let grouped = group.is_some() && (composited || (isolated && blends));
        if grouped {
            let group = Group {
                alpha: state.fill_alpha,
                area: bbox.and_then(|bbox| device_box(bbox, state.ctm)),
                blend: state.blend,
                blends,
                isolated,
                mask: state.soft_mask,
                single: false,
            };
            self.device.push_group(&group);
            self.state.fill_alpha = 1.0;
            self.state.stroke_alpha = 1.0;
            self.state.blend = BlendMode::Normal;
            self.state.soft_mask = None;
        }
        if let Some(bbox) = bbox {
            let mut clip = Path::default();
            clip.rectangle(bbox);
            self.device.push_clip(&ClipPath { path: &clip, rule: FillRule::NonZero, transform: self.state.ctm });
            self.clips += 1;
        }
        let outer_path = std::mem::take(&mut self.path);
        let outer_base = std::mem::replace(&mut self.pattern_base, pattern_base.unwrap_or(self.state.ctm));
        self.resources.push(resources);
        self.forms.push(id.unwrap_or(ObjectId::new(0, 0)));

        // The form's `q` and `Q` balance on their own: the page's skipped
        // saves wait for the page's `Q`, and the form's cannot pop the page's.
        let outer_floor = std::mem::replace(&mut self.saved_floor, self.saved.len());
        let outer_ignored = std::mem::take(&mut self.ignored_saves);
        // On a page drawn as planes, a group that names its space blends
        // in it; one that does not blends in the space around it.
        let outer_plane = self.plane;
        if let (Some(plane), Some(group)) = (&mut self.plane, group_dict) {
            match group_blends_in_cmyk(self.store, group) {
                Ok(Some(cmyk)) => plane.through_rgb = !cmyk,
                Err(error) if is_fatal(&error) => return Err(error),
                Ok(None) | Err(_) => {}
            }
        }
        let result = self.run_content(&data);

        self.forms.pop();
        self.resources.pop();
        self.path = outer_path;
        self.pattern_base = outer_base;
        self.saved_floor = outer_floor;
        self.restore_to(depth);
        self.ignored_saves = outer_ignored;
        self.plane = outer_plane;
        if grouped {
            self.device.pop_group();
        }
        result
    }
}

// ========================================================================
// GraphicsState
// ========================================================================

/// Whether `op` sets a fill or stroke color or color space.
fn sets_color(op: &Op) -> bool {
    matches!(
        op,
        Op::SetFillCmyk(_)
            | Op::SetFillColor(_)
            | Op::SetFillColorN(_)
            | Op::SetFillColorSpace(_)
            | Op::SetFillGray(_)
            | Op::SetFillRgb(_)
            | Op::SetStrokeCmyk(_)
            | Op::SetStrokeColor(_)
            | Op::SetStrokeColorN(_)
            | Op::SetStrokeColorSpace(_)
            | Op::SetStrokeGray(_)
            | Op::SetStrokeRgb(_)
    )
}

impl GraphicsState {
    /// The fill color as drawn on `plane`.
    fn fill_rgba(&self, plane: Option<Plane>) -> Rgba {
        let overprint = self.overprint.fill && self.overprint.keeps_zeros;
        self.fill.overprinted_rgba(self.fill_alpha, plane, overprint)
    }

    /// The stroke color as drawn on `plane`.
    fn stroke_rgba(&self, plane: Option<Plane>) -> Rgba {
        let overprint = self.overprint.stroke && self.overprint.keeps_zeros;
        self.stroke.overprinted_rgba(self.stroke_alpha, plane, overprint)
    }

    /// The state a pattern's cell starts in at `ctm`: a fresh state, but
    /// with the alphas in effect where the pattern paints.
    fn for_cell(ctm: Transform, painting: &Self) -> Self {
        Self { fill_alpha: painting.fill_alpha, stroke_alpha: painting.stroke_alpha, ..Self::new(ctm) }
    }

    fn new(ctm: Transform) -> Self {
        Self {
            blend: BlendMode::Normal,
            color_locked: false,
            ctm,
            fill: PaintColor::new(ColorSpace::DeviceGray),
            fill_alpha: 1.0,
            overprint: Overprint::default(),
            stroke: PaintColor::new(ColorSpace::DeviceGray),
            stroke_alpha: 1.0,
            stroke_style: StrokeStyle::default(),
            soft_mask: None,
            text: TextState::default(),
        }
    }
}

// ========================================================================
// PaintColor
// ========================================================================

impl PaintColor {
    /// A space with its initial color.
    fn new(space: ColorSpace) -> Self {
        Self { components: space.initial_color(), pattern: None, space }
    }

    /// A device color from as many components as it has: gray, RGB or
    /// CMYK.
    /// The color an uncolored pattern paints in: its components in the
    /// Pattern space's base, or in the device space with as many.
    fn uncolored_tint(fill: &Self) -> Self {
        match &fill.space {
            ColorSpace::Pattern(Some(base)) => Self::device(ColorSpace::clone(base), &fill.components),
            ColorSpace::DeviceCmyk
            | ColorSpace::DeviceGray
            | ColorSpace::DeviceRgb
            | ColorSpace::Icc(_)
            | ColorSpace::Indexed(_)
            | ColorSpace::Lab(_)
            | ColorSpace::Pattern(None)
            | ColorSpace::Tinted(_) => Self::from_components(&fill.components),
        }
    }

    fn from_components(components: &[f32]) -> Self {
        let space = match components.len() {
            1 => ColorSpace::DeviceGray,
            4 => ColorSpace::DeviceCmyk,
            _ => ColorSpace::DeviceRgb,
        };
        let components = if components.len() == space.components() { components } else { &[0.0, 0.0, 0.0] };
        Self::device(space, components)
    }

    fn device(space: ColorSpace, components: &[f32]) -> Self {
        Self { components: components.to_vec(), pattern: None, space }
    }

    /// The color with `alpha`, as drawn on `plane` if the page is drawn
    /// as two.
    fn rgba(&self, alpha: f32, plane: Option<Plane>) -> Rgba {
        let [r, g, b] = self.space.to_drawn(&self.components, plane);
        Rgba { a: alpha, b, g, r }
    }

    /// The color as [`Self::rgba`] gives it, but clear on a CMYK plane
    /// whose inks it leaves at zero while `keeps_zeros`, overprint mode 1,
    /// is on: those inks keep what lies below, as in MuPDF.
    fn overprinted_rgba(&self, alpha: f32, plane: Option<Plane>, keeps_zeros: bool) -> Rgba {
        let kept = keeps_zeros
            && self.space.is_cmyk()
            && plane.is_some_and(|plane| {
                let inks = match plane.inks {
                    PlaneInks::Black => self.components.get(3..4),
                    PlaneInks::Process => self.components.get(..3),
                };
                !plane.through_rgb && inks.is_some_and(|inks| inks.iter().all(|&ink| ink == 0.0))
            });
        self.rgba(if kept { 0.0 } else { alpha }, plane)
    }
}

// ========================================================================
// Operands in dictionaries
// ========================================================================

fn numbers(object: &Object) -> Option<Vec<f32>> {
    #[expect(clippy::cast_possible_truncation, reason = "geometry is f32")]
    object.as_array().ok()?.iter().map(|item| item.as_number().ok().map(|value| value as f32)).collect()
}

/// A `/Matrix` entry.
#[expect(clippy::many_single_char_names, reason = "the matrix entries as the standard names them")]
pub(crate) fn read_transform(object: &Object) -> Option<Transform> {
    let [a, b, c, d, e, f] = numbers(object)?.try_into().ok()?;
    Some(Transform { a, b, c, d, e, f })
}

fn read_rect(object: &Object) -> Option<Rectangle> {
    let [x0, y0, x1, y1] = numbers(object)?.try_into().ok()?;
    Some(Rectangle { height: y1 - y0, width: x1 - x0, x: x0, y: y0 })
}

/// The background shown under `shading`. Under a clip, it shows an
/// axial or radial shading's only: a mesh, function-based ones included,
/// paints over it there with clear pixels where the mesh is not.
fn shown_background(shading: &Shading, clipped: bool) -> Option<Rgba> {
    let shows = match shading.geometry {
        ShadingGeometry::Axial(_) | ShadingGeometry::Radial(_) => true,
        ShadingGeometry::Mesh(_) | ShadingGeometry::OffsetMesh(_) => !clipped,
    };
    shading.background.filter(|_| shows)
}

/// The four corners of the box between two opposite corners.
fn rect_corners((low, high): (Point, Point)) -> [Point; 4] {
    [low, Point { x: high.x, y: low.y }, high, Point { x: low.x, y: high.y }]
}

/// A `/BM` entry: a name, or an array whose first known name wins.
fn read_blend(object: &Object) -> BlendMode {
    let name = |object: &Object| object.as_name().ok().and_then(BlendMode::from_name);
    match object.as_array() {
        Ok(names) => names.iter().find_map(name),
        Err(_) => name(object),
    }
    .unwrap_or_default()
}

/// A `/D` entry: `[[dash array] phase]`.
fn read_dash(store: &Store, object: &Object) -> Result<Option<DashPattern>> {
    let Ok(items) = object.as_array() else { return Ok(None) };
    let (Some(array), Some(phase)) = (items.first(), items.get(1)) else { return Ok(None) };
    let array = numbers(&*store.resolve(array)?);
    #[expect(clippy::cast_possible_truncation, reason = "geometry is f32")]
    let phase = store.resolve(phase)?.as_number().ok().map(|phase| phase as f32);
    Ok(array.zip(phase).map(|(array, phase)| DashPattern { array, phase }))
}

/// Whether two boxes of device space meet, or nearly: within the pixel
/// that the edge of either may cover in part.
fn touches(a: Rectangle, b: Rectangle) -> bool {
    a.x - 1.0 <= b.x + b.width
        && b.x - 1.0 <= a.x + a.width
        && a.y - 1.0 <= b.y + b.height
        && b.y - 1.0 <= a.y + a.height
}

/// The device box that `rect` covers through `to_device`, if finite.
fn device_box(rect: Rectangle, to_device: Transform) -> Option<Rectangle> {
    let corners = [(0.0, 0.0), (rect.width, 0.0), (0.0, rect.height), (rect.width, rect.height)]
        .map(|(x, y)| to_device.apply(Point { x: rect.x + x, y: rect.y + y }));
    let (mut low, mut high) = (corners[0], corners[0]);
    for corner in &corners[1..] {
        (low.x, low.y) = (low.x.min(corner.x), low.y.min(corner.y));
        (high.x, high.y) = (high.x.max(corner.x), high.y.max(corner.y));
    }
    let area = Rectangle { height: high.y - low.y, width: high.x - low.x, x: low.x, y: low.y };
    [area.x, area.y, area.width, area.height].iter().all(|value| value.is_finite()).then_some(area)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::syntax::Name;

    use super::*;
    use crate::internal::content::icc::tests::press;
    use crate::internal::content::ops::Point;

    /// What a device was asked to do, in order.
    #[derive(Debug, PartialEq)]
    enum Event {
        Fill {
            color: [f32; 3],
            transform: Transform,
        },
        /// A glyph shown: its code, its Unicode, and where its origin lies.
        Glyph {
            code: u32,
            origin: Point,
            unicode: Option<String>,
        },
        /// Where the image's pixels live, to tell copies apart.
        Image(usize),
        /// A group pushed, and whether a soft mask shapes it.
        PushGroup {
            masked: bool,
        },
        BeginMask,
        PopClip,
        PushClip,
        PushStrokeClip,
        /// From shading space to device space.
        Shading(Transform),
        Stroke,
    }

    #[derive(Default)]
    struct Recorder {
        /// Whether the recorder takes glyphs, and with them no outlines.
        glyphs: bool,
        /// Whether the recorder takes no images, so none are decoded.
        skips_images: bool,
        /// Each soft mask begun, in order.
        masks: Vec<MaskStart>,
        events: Vec<Event>,
        paths: Vec<Path>,
        /// Each clip's device-space bounds, in order.
        clips: Vec<Option<(Point, Point)>>,
        /// Whether each image drawn snaps to the pixel grid, in order.
        grid_fits: Vec<bool>,
        /// What each glyph shown said beyond its code, in order.
        glyph_facts: Vec<GlyphFacts>,
        /// Whether the recorder stops the page at its first fill or glyph.
        stops: bool,
    }

    /// The parts of a shown glyph the tests check besides its place.
    #[derive(Debug, PartialEq)]
    struct GlyphFacts {
        color: [f32; 3],
        mcid: Option<u32>,
        visible: bool,
    }

    impl Recorder {
        fn flow(&self) -> ControlFlow<()> {
            if self.stops { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        }
    }

    impl Device for Recorder {
        fn fill_path(&mut self, fill: &FillPath<'_>) -> ControlFlow<()> {
            let Rgba { b, g, r, .. } = fill.color;
            self.events.push(Event::Fill { color: [r, g, b], transform: fill.transform });
            self.paths.push(fill.path.clone());
            self.flow()
        }

        fn supports_glyphs(&self) -> bool {
            self.glyphs
        }

        fn show_glyph(&mut self, glyph: &ShowGlyph<'_>) -> ControlFlow<()> {
            self.events.push(Event::Glyph {
                code: glyph.code.value,
                origin: glyph.origin,
                unicode: glyph.unicode.map(String::from),
            });
            let Rgba { b, g, r, .. } = glyph.color;
            self.glyph_facts.push(GlyphFacts { color: [r, g, b], mcid: glyph.mcid, visible: glyph.visible });
            self.flow()
        }

        fn supports_outlines(&self) -> bool {
            !self.glyphs
        }

        fn supports_images(&self) -> bool {
            !self.skips_images
        }

        fn stroke_path(&mut self, stroke: &StrokePath<'_>) -> ControlFlow<()> {
            self.events.push(Event::Stroke);
            self.paths.push(stroke.path.clone());
            ControlFlow::Continue(())
        }

        fn push_clip(&mut self, clip: &ClipPath<'_>) {
            self.events.push(Event::PushClip);
            self.clips.push(clip.path.bounds(clip.transform));
        }

        fn draw_image(&mut self, draw: &DrawImage<'_>) -> ControlFlow<()> {
            self.events.push(Event::Image(draw.image.data.as_ptr() as usize));
            self.grid_fits.push(draw.grid_fit);
            ControlFlow::Continue(())
        }

        fn supports_masks(&self) -> bool {
            true
        }

        fn fill_shading(&mut self, fill: &FillShading<'_>) -> ControlFlow<()> {
            self.events.push(Event::Shading(fill.transform));
            ControlFlow::Continue(())
        }

        fn begin_mask(&mut self, start: &MaskStart) {
            self.masks.push(*start);
            self.events.push(Event::BeginMask);
        }

        fn end_mask(&mut self) -> Option<MaskId> {
            Some(MaskId::new(0))
        }

        fn push_stroke_clip(&mut self, _stroke: &StrokePath<'_>) {
            self.events.push(Event::PushStrokeClip);
        }

        fn push_group(&mut self, group: &Group) {
            self.events.push(Event::PushGroup { masked: group.mask.is_some() });
        }

        fn pop_clip(&mut self) {
            self.events.push(Event::PopClip);
        }
    }

    fn stream(store: &mut Store, dict: Dictionary, data: &[u8]) -> ObjectId {
        store.insert(Object::Stream(Stream::new(dict, data.to_vec())))
    }

    fn draw(store: &Store, contents: ObjectId, resources: Dictionary) -> (Result<()>, Recorder) {
        draw_with(store, contents, resources, Recorder::default())
    }

    fn draw_with(
        store: &Store,
        contents: ObjectId,
        resources: Dictionary,
        recorder: Recorder,
    ) -> (Result<()>, Recorder) {
        let (result, recorder) = draw_flow(store, contents, resources, recorder);
        (result.map(|_| ()), recorder)
    }

    /// Draws as [`draw_with`] does, keeping whether the device stopped.
    fn draw_flow(
        store: &Store,
        contents: ObjectId,
        resources: Dictionary,
        mut recorder: Recorder,
    ) -> (Result<ControlFlow<()>>, Recorder) {
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let result = draw_page(store, &page, Transform::IDENTITY, &mut recorder);
        (result, recorder)
    }

    /// The resources of a page showing Helvetica, with `extra` added to
    /// the font.
    fn helvetica(extra: Vec<(&[u8], Object)>) -> Dictionary {
        let mut font = Dictionary::from_iter([
            (Name::from(b"BaseFont"), Object::Name(Name::from(b"Helvetica"))),
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Type1"))),
            (Name::from(b"Type"), Object::Name(Name::from(b"Font"))),
        ]);
        for (key, value) in extra {
            font.insert(key, value);
        }
        let entries = Dictionary::from_iter([(Name::from(b"F1"), Object::Dictionary(font))]);
        Dictionary::from_iter([(Name::from(b"Font"), Object::Dictionary(entries))])
    }

    fn translate(e: f32, f: f32) -> Transform {
        Transform { e, f, ..Transform::IDENTITY }
    }

    fn xobjects(name: &[u8], id: ObjectId) -> Dictionary {
        let entries = Dictionary::from_iter([(Name::from(name), Object::Reference(id))]);
        Dictionary::from_iter([(Name::from(b"XObject"), Object::Dictionary(entries))])
    }

    fn form_dict(bbox: bool) -> Dictionary {
        let mut dict = Dictionary::from_iter([(Name::from(b"Subtype"), Object::Name(Name::from(b"Form")))]);
        if bbox {
            dict.insert(b"BBox", Object::Array([0, 0, 10, 10].map(Object::Integer).to_vec()));
        }
        dict
    }

    #[test]
    fn test_matrices_apply_innermost_first() {
        let mut store = Store::new(Limits::default());
        let contents = stream(&mut store, Dictionary::new(), b"2 0 0 2 10 10 cm 1 0 0 1 5 5 cm 0 0 1 1 re f");
        let (result, recorder) = draw(&store, contents, Dictionary::new());
        result.unwrap();
        let scaled = Transform { a: 2.0, d: 2.0, ..translate(20.0, 20.0) };
        assert_eq!(recorder.events, [Event::Fill { color: [0.0; 3], transform: scaled }]);
    }

    #[test]
    fn test_device_cmyk_takes_the_documents_profile() {
        let fill = |store: &mut Store, resources: Dictionary| {
            let contents = stream(store, Dictionary::new(), b"0.7843 0.1176 0.3529 0.1569 k 0 0 1 1 re f");
            let (result, recorder) = draw(store, contents, resources);
            result.unwrap();
            let [Event::Fill { color, .. }] = recorder.events[..] else { panic!("{:?}", recorder.events) };
            color.map(|channel| (channel * 255.0).round())
        };
        // By the bundled press, then by the document's own.
        let (plain, printed) = ([0.0, 146.0, 151.0], [75.0, 131.0, 147.0]);
        let mut store = Store::new(Limits::default());
        let components = Dictionary::from_iter([(Name::from(b"N"), Object::Integer(4))]);
        let profile = Object::Reference(stream(&mut store, components, &press()));
        let default = |space: Object| {
            let spaces = Dictionary::from_iter([(Name::from(b"DefaultCMYK"), space)]);
            Dictionary::from_iter([(Name::from(b"ColorSpace"), Object::Dictionary(spaces))])
        };
        let icc_based = Object::Array(vec![Object::Name(Name::from(b"ICCBased")), profile.clone()]);
        assert_eq!(fill(&mut store, Dictionary::new()), plain);
        assert_eq!(fill(&mut store, default(icc_based)), printed, "by the page's /DefaultCMYK");
        let gone = Object::Array(vec![Object::Name(Name::from(b"ICCBased")), Object::Integer(1)]);
        assert_eq!(fill(&mut store, default(gone)), plain, "a default that does not read");
        let intent = Dictionary::from_iter([(Name::from(b"DestOutputProfile"), profile)]);
        let catalog =
            Dictionary::from_iter([(Name::from(b"OutputIntents"), Object::Array(vec![Object::Dictionary(intent)]))]);
        let root = store.insert(Object::Dictionary(catalog));
        store.set_trailer_key(b"Root", Object::Reference(root));
        assert_eq!(fill(&mut store, Dictionary::new()), printed, "by the document's output intent");
    }

    #[test]
    fn test_restore_pops_clips_and_color() {
        let mut store = Store::new(Limits::default());
        let data = b"q 0 0 9 9 re W n 1 0 0 rg 0 0 5 5 re f Q 0 0 1 1 re f";
        let contents = stream(&mut store, Dictionary::new(), data);
        let (result, recorder) = draw(&store, contents, Dictionary::new());
        result.unwrap();
        let identity = Transform::IDENTITY;
        assert_eq!(
            recorder.events,
            [
                Event::PushClip,
                Event::Fill { color: [1.0, 0.0, 0.0], transform: identity },
                Event::PopClip,
                Event::Fill { color: [0.0; 3], transform: identity },
            ]
        );
    }

    #[test]
    fn test_unmatched_restore_in_a_form_leaves_the_page_state() {
        let mut store = Store::new(Limits::default());
        let form = stream(&mut store, form_dict(false), b"Q Q");
        let contents = stream(&mut store, Dictionary::new(), b"q 1 g /X Do 0 0 1 1 re f Q");
        let (result, recorder) = draw(&store, contents, xobjects(b"X", form));
        result.unwrap();
        assert_eq!(recorder.events, [Event::Fill { color: [1.0; 3], transform: Transform::IDENTITY }]);
    }

    #[test]
    fn test_saves_past_the_cap_still_wait_for_the_page_restore_after_a_form() {
        // The page saves one more state than the cap keeps, then restores
        // once: that restore matches the skipped save, so white stays.
        let mut store = Store::new(Limits::default());
        let form = stream(&mut store, form_dict(false), b"");
        let mut data = b"q ".repeat(MAX_SAVED_STATES + 1);
        data.extend(b"1 g /X Do Q 0 0 1 1 re f");
        let contents = stream(&mut store, Dictionary::new(), &data);
        let (result, recorder) = draw(&store, contents, xobjects(b"X", form));
        result.unwrap();
        assert_eq!(recorder.events, [Event::Fill { color: [1.0; 3], transform: Transform::IDENTITY }]);
    }

    #[test]
    fn test_form_state_is_restored_even_if_unbalanced() {
        let mut store = Store::new(Limits::default());
        let mut dict = form_dict(true);
        dict.insert(b"Matrix", Object::Array([1, 0, 0, 1, 7, 0].map(Object::Integer).to_vec()));
        let form = stream(&mut store, dict, b"q q 1 g 0 0 9 9 re W n 0 0 1 1 re f");
        let contents = stream(&mut store, Dictionary::new(), b"/X Do 0 0 1 1 re f");
        let (result, recorder) = draw(&store, contents, xobjects(b"X", form));
        result.unwrap();
        assert_eq!(
            recorder.events,
            [
                Event::PushClip,
                Event::PushClip,
                Event::Fill { color: [1.0; 3], transform: translate(7.0, 0.0) },
                Event::PopClip,
                Event::PopClip,
                Event::Fill { color: [0.0; 3], transform: Transform::IDENTITY },
            ]
        );
    }

    /// A colored tiling pattern `/P` of 10 by 10 cells, each with a unit
    /// square at its corner.
    fn square_tiles(store: &mut Store) -> Dictionary {
        let mut dict = Dictionary::from_iter([
            (Name::from(b"PatternType"), Object::Integer(1)),
            (Name::from(b"PaintType"), Object::Integer(1)),
            (Name::from(b"XStep"), Object::Integer(10)),
            (Name::from(b"YStep"), Object::Integer(10)),
        ]);
        dict.insert(b"BBox", Object::Array([0, 0, 10, 10].map(Object::Integer).to_vec()));
        let pattern = stream(store, dict, b"0 0 1 1 re f");
        let patterns = Dictionary::from_iter([(Name::from(b"P"), Object::Reference(pattern))]);
        Dictionary::from_iter([(Name::from(b"Pattern"), Object::Dictionary(patterns))])
    }

    /// Where each fill in `events` was placed.
    fn fill_transforms(events: &[Event]) -> Vec<Transform> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Fill { transform, .. } => Some(*transform),
                Event::BeginMask
                | Event::Glyph { .. }
                | Event::Image(_)
                | Event::PopClip
                | Event::PushClip
                | Event::PushGroup { .. }
                | Event::PushStrokeClip
                | Event::Shading(_)
                | Event::Stroke => None,
            })
            .collect()
    }

    #[test]
    fn test_mask_backdrop_defaults_to_zero_components() {
        let mut store = Store::new(Limits::default());
        let mut backdrop = |space: &[u8]| {
            let attributes = Dictionary::from_iter([(Name::from(b"CS"), Object::Name(Name::from(space)))]);
            let mut dict = form_dict(true);
            dict.insert(b"Group", Object::Dictionary(attributes));
            let group = stream(&mut store, dict, b"q Q");
            let mask = Dictionary::from_iter([
                (Name::from(b"S"), Object::Name(Name::from(b"Luminosity"))),
                (Name::from(b"G"), Object::Reference(group)),
            ]);
            let state = Dictionary::from_iter([(Name::from(b"SMask"), Object::Dictionary(mask))]);
            let states = Dictionary::from_iter([(Name::from(b"M"), Object::Dictionary(state))]);
            let resources = Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))]);
            let contents = stream(&mut store, Dictionary::new(), b"/M gs");
            let (result, recorder) = draw(&store, contents, resources);
            result.unwrap();
            let [MaskStart { backdrop: Rgba { b, g, r, .. }, .. }] = recorder.masks[..] else {
                panic!("{:?}", recorder.masks)
            };
            [r, g, b]
        };
        assert_eq!(backdrop(b"DeviceRGB"), [0.0; 3]);
        // Zero CMYK is white, so an empty mask group hides nothing.
        assert_eq!(backdrop(b"DeviceCMYK").map(|channel| (channel * 255.0).round()), [255.0; 3]);
    }

    #[test]
    fn test_soft_mask_set_twice_in_place_renders_once() {
        let mut store = Store::new(Limits::default());
        let group = stream(&mut store, form_dict(true), b"1 g 0 0 5 10 re f");
        let mask = Dictionary::from_iter([
            (Name::from(b"S"), Object::Name(Name::from(b"Luminosity"))),
            (Name::from(b"G"), Object::Reference(group)),
        ]);
        let state = Dictionary::from_iter([(Name::from(b"SMask"), Object::Dictionary(mask))]);
        let states = Dictionary::from_iter([(Name::from(b"M"), Object::Dictionary(state))]);
        let resources = Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))]);
        // The third is set after a move, so it renders again.
        let contents = stream(&mut store, Dictionary::new(), b"/M gs /M gs 1 0 0 1 3 0 cm /M gs");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        assert_eq!(recorder.events.iter().filter(|event| **event == Event::BeginMask).count(), 2);
    }

    #[test]
    fn test_image_soft_mask_overrides_the_state_mask() {
        let mut store = Store::new(Limits::default());
        let group = stream(&mut store, form_dict(true), b"1 g 0 0 5 10 re f");
        let mask = Dictionary::from_iter([
            (Name::from(b"S"), Object::Name(Name::from(b"Luminosity"))),
            (Name::from(b"G"), Object::Reference(group)),
        ]);
        let state = Dictionary::from_iter([(Name::from(b"SMask"), Object::Dictionary(mask))]);
        let gray = |width: i64| {
            Dictionary::from_iter([
                (Name::from(b"Subtype"), Object::Name(Name::from(b"Image"))),
                (Name::from(b"Width"), Object::Integer(width)),
                (Name::from(b"Height"), Object::Integer(1)),
                (Name::from(b"ColorSpace"), Object::Name(Name::from(b"DeviceGray"))),
                (Name::from(b"BitsPerComponent"), Object::Integer(8)),
            ])
        };
        let own_mask = stream(&mut store, gray(1), &[128]);
        let mut masked = gray(1);
        masked.insert(b"SMask", Object::Reference(own_mask));
        let masked = stream(&mut store, masked, &[0]);
        let plain = stream(&mut store, gray(1), &[0]);
        let xobjects = Dictionary::from_iter([
            (Name::from(b"I"), Object::Reference(masked)),
            (Name::from(b"J"), Object::Reference(plain)),
        ]);
        let resources = Dictionary::from_iter([
            (
                Name::from(b"ExtGState"),
                Object::Dictionary(Dictionary::from_iter([(Name::from(b"M"), Object::Dictionary(state))])),
            ),
            (Name::from(b"XObject"), Object::Dictionary(xobjects)),
        ]);
        // The state mask still holds for the plain image drawn after.
        let contents = stream(&mut store, Dictionary::new(), b"/M gs /I Do /J Do");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        let groups: Vec<&Event> =
            recorder.events.iter().filter(|event| matches!(event, Event::PushGroup { .. })).collect();
        assert_eq!(groups, [&Event::PushGroup { masked: true }]);
        let last_two = &recorder.events[recorder.events.len() - 2..];
        assert!(matches!(last_two, [Event::PushGroup { masked: true }, Event::Image(_)]), "{:?}", recorder.events);
    }

    /// A page that draws a two pixel gray image, `/I`, twice: its
    /// contents and its resources.
    fn page_with_image(store: &mut Store) -> (ObjectId, Dictionary) {
        let image = Dictionary::from_iter([
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Image"))),
            (Name::from(b"Width"), Object::Integer(2)),
            (Name::from(b"Height"), Object::Integer(1)),
            (Name::from(b"ColorSpace"), Object::Name(Name::from(b"DeviceGray"))),
            (Name::from(b"BitsPerComponent"), Object::Integer(8)),
        ]);
        let image = stream(store, image, &[0, 255]);
        let xobjects = Dictionary::from_iter([(Name::from(b"I"), Object::Reference(image))]);
        let resources = Dictionary::from_iter([(Name::from(b"XObject"), Object::Dictionary(xobjects))]);
        let contents = stream(store, Dictionary::new(), b"q 2 0 0 1 0 0 cm /I Do Q q 2 0 0 1 5 5 cm /I Do Q");
        (contents, resources)
    }

    #[test]
    fn test_image_is_decoded_once_until_an_edit() {
        let mut store = Store::new(Limits::default());
        let (contents, resources) = page_with_image(&mut store);
        let (result, recorder) = draw(&store, contents, resources.clone());
        result.unwrap();
        let [Event::Image(first), Event::Image(second)] = recorder.events[..] else { panic!("{:?}", recorder.events) };
        assert_eq!(first, second);
        // The next tile of the page shows the very same pixels.
        let (_, recorder) = draw(&store, contents, resources);
        assert!(matches!(recorder.events[..], [Event::Image(next), _] if next == first), "{:?}", recorder.events);
        let kept = store.shared::<ImageCache>();
        store.insert(Object::Null);
        assert!(!Arc::ptr_eq(&kept, &store.shared()));
    }

    #[test]
    fn test_page_pays_for_an_image_drawn_before() {
        // Room for either half of what the page decodes, but not for both.
        let mut store = Store::new(Limits::default().with_max_page_decoded_bytes(52));
        let (contents, resources) = page_with_image(&mut store);
        for draws in 0..2 {
            let (_, recorder) = draw(&store, contents, resources.clone());
            assert!(recorder.events.is_empty(), "draw {draws}: {:?}", recorder.events);
        }
    }

    #[test]
    fn test_pattern_stroke_fills_tiles_inside_the_stroke() {
        let mut store = Store::new(Limits::default());
        let resources = square_tiles(&mut store);
        let contents = stream(&mut store, Dictionary::new(), b"/Pattern CS /P SCN 2 w 0 5 m 20 5 l S");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        let fills = fill_transforms(&recorder.events);
        assert!(fills.contains(&translate(0.0, 0.0)) && fills.contains(&translate(10.0, 0.0)), "{fills:?}");
        assert!(!recorder.events.contains(&Event::Stroke));
        assert_eq!(recorder.events.first(), Some(&Event::PushStrokeClip));
        assert_eq!(recorder.events.last(), Some(&Event::PopClip));
    }

    #[test]
    fn test_form_patterns_are_placed_in_the_space_its_matrix_makes() {
        let mut store = Store::new(Limits::default());
        let mut dict = form_dict(false);
        dict.insert(b"Matrix", Object::Array([2, 0, 0, 2, 0, 0].map(Object::Integer).to_vec()));
        dict.insert(b"Resources", Object::Dictionary(square_tiles(&mut store)));
        let form = stream(&mut store, dict, b"/Pattern cs /P scn 0 0 15 5 re f");
        let resources = Dictionary::from_iter([(
            Name::from(b"XObject"),
            Object::Dictionary(Dictionary::from_iter([(Name::from(b"F"), Object::Reference(form))])),
        )]);
        let contents = stream(&mut store, Dictionary::new(), b"/F Do");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        // Cells twice their size, a doubled step apart.
        let doubled = Transform { a: 2.0, d: 2.0, ..Transform::IDENTITY };
        let fills = fill_transforms(&recorder.events);
        assert!(fills.contains(&doubled) && fills.contains(&Transform { e: 20.0, ..doubled }), "{fills:?}");
    }

    /// Resources with `/P`, an axial red to yellow shading pattern over a
    /// green background.
    fn axial_pattern() -> Dictionary {
        let numbers = |values: &[i64]| Object::Array(values.iter().map(|&value| Object::Integer(value)).collect());
        let function = Dictionary::from_iter([
            (Name::from(b"FunctionType"), Object::Integer(2)),
            (Name::from(b"Domain"), numbers(&[0, 1])),
            (Name::from(b"C0"), numbers(&[1, 0, 0])),
            (Name::from(b"C1"), numbers(&[1, 1, 0])),
            (Name::from(b"N"), Object::Integer(1)),
        ]);
        let shading = Dictionary::from_iter([
            (Name::from(b"ShadingType"), Object::Integer(2)),
            (Name::from(b"ColorSpace"), Object::Name(Name::from(b"DeviceRGB"))),
            (Name::from(b"Coords"), numbers(&[0, 0, 10, 0])),
            (Name::from(b"Function"), Object::Dictionary(function)),
            (Name::from(b"Background"), numbers(&[0, 1, 0])),
        ]);
        let pattern = Dictionary::from_iter([
            (Name::from(b"PatternType"), Object::Integer(2)),
            (Name::from(b"Shading"), Object::Dictionary(shading)),
        ]);
        let patterns = Dictionary::from_iter([(Name::from(b"P"), Object::Dictionary(pattern))]);
        Dictionary::from_iter([(Name::from(b"Pattern"), Object::Dictionary(patterns))])
    }

    #[test]
    fn test_mesh_background_shows_only_with_no_clip() {
        let mut store = Store::new(Limits::default());
        let numbers = |values: &[i64]| Object::Array(values.iter().map(|&value| Object::Integer(value)).collect());
        let function = Dictionary::from_iter([
            (Name::from(b"FunctionType"), Object::Integer(4)),
            (Name::from(b"Domain"), numbers(&[0, 1, 0, 1])),
            (Name::from(b"Range"), numbers(&[0, 1, 0, 1, 0, 1])),
        ]);
        let function = stream(&mut store, function, b"{ pop pop 1 0 0 }");
        // A function-based shading, drawn as a mesh, over a green
        // background; and the axial pattern's, which shows under a clip.
        let mesh = Dictionary::from_iter([
            (Name::from(b"ShadingType"), Object::Integer(1)),
            (Name::from(b"ColorSpace"), Object::Name(Name::from(b"DeviceRGB"))),
            (Name::from(b"Function"), Object::Reference(function)),
            (Name::from(b"Background"), numbers(&[0, 1, 0])),
        ]);
        let mut resources = axial_pattern();
        let Some(Object::Dictionary(patterns)) = resources.get(b"Pattern").cloned() else { unreachable!() };
        let Some(Object::Dictionary(pattern)) = patterns.get(b"P").cloned() else { unreachable!() };
        let axial = pattern.get(b"Shading").cloned().unwrap();
        let shadings = Dictionary::from_iter([(Name::from(b"M"), Object::Dictionary(mesh)), (Name::from(b"A"), axial)]);
        resources.insert(b"Shading", Object::Dictionary(shadings));
        let fills = |source: &'static [u8], store: &mut Store| {
            let contents = stream(store, Dictionary::new(), source);
            let (result, recorder) = draw(store, contents, resources.clone());
            result.unwrap();
            recorder.events.iter().filter(|event| matches!(event, Event::Fill { .. })).count()
        };
        assert_eq!(fills(b"/M sh", &mut store), 1);
        assert_eq!(fills(b"0 0 5 5 re W n /M sh", &mut store), 0);
        assert_eq!(fills(b"0 0 5 5 re W n /A sh", &mut store), 1);
    }

    #[test]
    fn test_stencil_with_a_pattern_fills_through_its_mask() {
        let mut store = Store::new(Limits::default());
        let contents = stream(
            &mut store,
            Dictionary::new(),
            b"/Pattern cs /P scn 20 0 0 10 0 0 cm BI /IM true /W 1 /H 1 ID \x00 EI",
        );
        let (result, recorder) = draw(&store, contents, axial_pattern());
        result.unwrap();
        // The stencil draws into a mask, then the pattern's background
        // fills the unit square through it, rather than black painting.
        let [
            Event::BeginMask,
            Event::Image(_),
            Event::PushGroup { masked: true },
            Event::Fill { color, transform },
            Event::Shading(_),
        ] = &recorder.events[..]
        else {
            panic!("{:?}", recorder.events)
        };
        assert_eq!(*color, [0.0, 1.0, 0.0]);
        assert_eq!(transform.a, 20.0);
        // The mask covers the image, not the canvas.
        let area = recorder.masks.first().and_then(|mask| mask.area);
        assert_eq!(area, Some(Rectangle { height: 10.0, width: 20.0, x: 0.0, y: 0.0 }));
        let unit = (Point { x: 0.0, y: 0.0 }, Point { x: 1.0, y: 1.0 });
        assert_eq!(recorder.paths.last().and_then(|path| path.bounds(Transform::IDENTITY)), Some(unit));
    }

    #[test]
    fn test_shading_bbox_clips_the_shading() {
        let mut store = Store::new(Limits::default());
        let shading_of = |bbox: bool| {
            let mut resources = axial_pattern();
            let Some(Object::Dictionary(patterns)) = resources.get(b"Pattern").cloned() else { unreachable!() };
            let Some(Object::Dictionary(pattern)) = patterns.get(b"P").cloned() else { unreachable!() };
            let Some(Object::Dictionary(mut shading)) = pattern.get(b"Shading").cloned() else { unreachable!() };
            if bbox {
                shading.insert(b"BBox", Object::Array([0, 0, 5, 5].map(Object::Integer).to_vec()));
            }
            let shadings = Dictionary::from_iter([(Name::from(b"S"), Object::Dictionary(shading))]);
            resources.insert(b"Shading", Object::Dictionary(shadings));
            resources
        };
        let contents = stream(&mut store, Dictionary::new(), b"/S sh");
        // The background paints first, outside the box's clip.
        let (result, recorder) = draw(&store, contents, shading_of(true));
        result.unwrap();
        let shading = Event::Shading(Transform::IDENTITY);
        let events = &recorder.events[..];
        assert!(
            matches!(events, [Event::Fill { .. }, Event::PushClip, s, Event::PopClip] if *s == shading),
            "{events:?}"
        );
        let (result, recorder) = draw(&store, contents, shading_of(false));
        result.unwrap();
        let events = &recorder.events[..];
        assert!(matches!(events, [Event::Fill { .. }, s] if *s == shading), "{events:?}");
        // A box scaled to 2.5 units clips to the 3 pixels it touches.
        let scaled = stream(&mut store, Dictionary::new(), b"0.5 0 0 0.5 0 0 cm /S sh");
        let (result, recorder) = draw(&store, scaled, shading_of(true));
        result.unwrap();
        let touched = (Point { x: 0.0, y: 0.0 }, Point { x: 3.0, y: 3.0 });
        assert_eq!(recorder.clips, [Some(touched)]);
    }

    #[cfg(feature = "standard-fonts")]
    #[test]
    fn test_pattern_text_fills_its_glyphs_together() {
        let mut store = Store::new(Limits::default());
        let font = Dictionary::from_iter([
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Type1"))),
            (Name::from(b"BaseFont"), Object::Name(Name::from(b"Helvetica"))),
        ]);
        let mut resources = axial_pattern();
        let fonts = Dictionary::from_iter([(Name::from(b"F"), Object::Dictionary(font))]);
        resources.insert(b"Font", Object::Dictionary(fonts));
        let contents = stream(&mut store, Dictionary::new(), b"/Pattern cs /P scn BT /F 10 Tf (AA) Tj ET");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        // One background fill covers both glyphs, not a plain fill each.
        let fills: Vec<_> = recorder.events.iter().filter(|event| matches!(event, Event::Fill { .. })).collect();
        assert!(matches!(fills.as_slice(), [Event::Fill { color: [0.0, 1.0, 0.0], .. }]), "{fills:?}");
    }

    #[test]
    fn test_tiling_pattern_fills_every_tile_inside_a_clip() {
        let mut store = Store::new(Limits::default());
        let resources = square_tiles(&mut store);
        let contents = stream(&mut store, Dictionary::new(), b"/Pattern cs /P scn 0 0 20 10 re f");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        let fills = fill_transforms(&recorder.events);
        // Both tiles under the filled area draw; tiles past it may too,
        // as the clip hides them.
        assert!(fills.contains(&translate(0.0, 0.0)) && fills.contains(&translate(10.0, 0.0)), "{fills:?}");
        assert!(fills.len() <= 12, "{fills:?}");
        assert_eq!(recorder.events.first(), Some(&Event::PushClip));
        assert_eq!(recorder.events.last(), Some(&Event::PopClip));
    }

    #[test]
    fn test_tile_copies_off_a_small_shape_are_not_run() {
        // Inside the tile one step along and one up, clear of the others.
        let mut store = Store::new(Limits::default());
        let resources = square_tiles(&mut store);
        let contents = stream(&mut store, Dictionary::new(), b"/Pattern cs /P scn 13 13 4 4 re f");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        assert_eq!(fill_transforms(&recorder.events), [translate(10.0, 10.0)]);
    }

    #[test]
    fn test_tiles_drawn_in_place_land_on_whole_pixels_as_pasted_copies_do() {
        let mut store = Store::new(Limits::default());
        let mut resources = square_tiles(&mut store);
        let Some(Object::Dictionary(patterns)) = resources.get(b"Pattern").cloned() else { unreachable!() };
        let Some(Object::Reference(pattern)) = patterns.get(b"P").cloned() else { unreachable!() };
        let mut dict = store.resolve(&Object::Reference(pattern)).unwrap().as_stream().unwrap().dict.clone();
        dict.insert(b"XStep", Object::Real(10.4));
        let pattern = stream(&mut store, dict, b"0 0 1 1 re f");
        resources.insert(
            b"Pattern",
            Object::Dictionary(Dictionary::from_iter([(Name::from(b"P"), Object::Reference(pattern))])),
        );
        let contents = stream(&mut store, Dictionary::new(), b"/Pattern cs /P scn 0 0 31 10 re f");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        // The copies 10.4 and 20.8 along are pasted at pixels 10 and 20.
        let lefts: Vec<f32> =
            fill_transforms(&recorder.events).iter().map(|fill| (fill.e * 1000.0).round() / 1000.0).collect();
        assert!(lefts.contains(&10.0) && lefts.contains(&20.0), "{lefts:?}");
        assert!(!lefts.contains(&10.4), "{lefts:?}");
    }

    #[test]
    fn test_uncolored_pattern_paints_only_its_tint_in_the_spaces_base() {
        let mut store = Store::new(Limits::default());
        let mut cell = Dictionary::from_iter([
            (Name::from(b"PatternType"), Object::Integer(1)),
            (Name::from(b"PaintType"), Object::Integer(2)),
            (Name::from(b"XStep"), Object::Integer(10)),
            (Name::from(b"YStep"), Object::Integer(10)),
        ]);
        cell.insert(b"BBox", Object::Array([0, 0, 10, 10].map(Object::Integer).to_vec()));
        // The cell's own colors are ignored.
        let pattern = stream(&mut store, cell, b"/DeviceGray cs 1 g 0 0 1 1 re f");
        let patterns = Dictionary::from_iter([(Name::from(b"P"), Object::Reference(pattern))]);
        let mut resources = Dictionary::from_iter([(Name::from(b"Pattern"), Object::Dictionary(patterns))]);
        // One spot tint that runs from white to red: a gray guess at the
        // lone component would paint white.
        let numbers = |values: [i64; 3]| Object::Array(values.map(Object::Integer).to_vec());
        let red = Dictionary::from_iter([
            (Name::from(b"FunctionType"), Object::Integer(2)),
            (Name::from(b"Domain"), Object::Array(vec![Object::Integer(0), Object::Integer(1)])),
            (Name::from(b"C0"), numbers([1, 1, 1])),
            (Name::from(b"C1"), numbers([1, 0, 0])),
            (Name::from(b"N"), Object::Integer(1)),
        ]);
        let ink = [b"Separation".as_slice(), b"Ink", b"DeviceRGB"].map(|name| Object::Name(Name::from(name)));
        let spot = Object::Array([ink.to_vec(), vec![Object::Dictionary(red)]].concat());
        let space = Object::Array(vec![Object::Name(Name::from(b"Pattern")), spot]);
        let spaces = Dictionary::from_iter([(Name::from(b"S"), space)]);
        resources.insert(b"ColorSpace", Object::Dictionary(spaces));
        let contents = stream(&mut store, Dictionary::new(), b"/S cs 1 /P scn 0 0 10 10 re f");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        let colors: Vec<[f32; 3]> = recorder
            .events
            .iter()
            .filter_map(|event| if let Event::Fill { color, .. } = event { Some(*color) } else { None })
            .collect();
        assert_eq!(colors, vec![[1.0, 0.0, 0.0]; colors.len().max(1)]);
    }

    #[test]
    fn test_type3_glyphs_run_at_each_advance() {
        let mut store = Store::new(Limits::default());
        let resources = square_type3(&mut store);
        let contents = stream(&mut store, Dictionary::new(), b"BT /F 10 Tf 5 0 Td (AA) Tj ET");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        let placed: Vec<(f32, f32)> = recorder
            .events
            .iter()
            .filter_map(|event| match event {
                Event::Fill { transform, .. } => Some(((transform.a * 1000.0).round(), transform.e.round())),
                Event::BeginMask
                | Event::Glyph { .. }
                | Event::Image(_)
                | Event::PopClip
                | Event::PushClip
                | Event::PushGroup { .. }
                | Event::PushStrokeClip
                | Event::Shading(_)
                | Event::Stroke => None,
            })
            .collect();
        // Each square is scaled to the 10 point size and placed one em on.
        assert_eq!(placed, [(10.0, 5.0), (10.0, 15.0)]);
    }

    #[test]
    fn test_invisible_type3_text_paints_only_colored_glyphs() {
        // As MuPDF draws them: a `d0` glyph paints its own colors even in
        // invisible text, while a `d1` glyph, only a shape, paints nothing.
        let fills = |procedure: &[u8]| {
            let mut store = Store::new(Limits::default());
            let resources = type3_font(&mut store, procedure);
            let contents = stream(&mut store, Dictionary::new(), b"BT 3 Tr /F 10 Tf (A) Tj ET");
            let (result, recorder) = draw(&store, contents, resources);
            result.unwrap();
            recorder.events.iter().filter(|event| matches!(event, Event::Fill { .. })).count()
        };
        assert_eq!(fills(b"1000 0 d0 1 0 0 rg 0 0 1000 1000 re f"), 1);
        assert_eq!(fills(b"1000 0 0 0 1000 1000 d1 0 0 1000 1000 re f"), 0);
    }

    #[test]
    fn test_uncolored_type3_glyph_filled_and_stroked_paints_in_both_colors() {
        // Mode 2 runs a `d1` glyph once in the fill color, then again in
        // the stroke color over it.
        let mut store = Store::new(Limits::default());
        let resources = type3_font(&mut store, b"1000 0 0 0 1000 1000 d1 0 0 1000 1000 re f");
        let contents = stream(&mut store, Dictionary::new(), b"1 0 0 rg 0 0 1 RG BT 2 Tr /F 10 Tf (A) Tj ET");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        let colors: Vec<[f32; 3]> = recorder
            .events
            .iter()
            .filter_map(|event| if let Event::Fill { color, .. } = event { Some(*color) } else { None })
            .collect();
        assert_eq!(colors, [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]);
    }

    /// Resources with `/F`, a Type 3 font whose `A` is a filled square.
    fn square_type3(store: &mut Store) -> Dictionary {
        // A square glyph a full em wide, in the default 1/1000 glyph space.
        type3_font(store, b"1000 0 d0 0 0 1000 1000 re f")
    }

    /// Resources with `/F`, a Type 3 font whose `A` runs `procedure`.
    fn type3_font(store: &mut Store, procedure: &[u8]) -> Dictionary {
        let glyph = stream(store, Dictionary::new(), procedure);
        let procs = Dictionary::from_iter([(Name::from(b"square"), Object::Reference(glyph))]);
        let differences = vec![Object::Integer(65), Object::Name(Name::from(b"square"))];
        let encoding = Dictionary::from_iter([(Name::from(b"Differences"), Object::Array(differences))]);
        let font = Dictionary::from_iter([
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Type3"))),
            (Name::from(b"CharProcs"), Object::Dictionary(procs)),
            (Name::from(b"Encoding"), Object::Dictionary(encoding)),
            (Name::from(b"FirstChar"), Object::Integer(65)),
            (Name::from(b"Widths"), Object::Array(vec![Object::Integer(1000)])),
        ]);
        let fonts = Dictionary::from_iter([(Name::from(b"F"), Object::Dictionary(font))]);
        Dictionary::from_iter([(Name::from(b"Font"), Object::Dictionary(fonts))])
    }

    #[test]
    fn test_images_in_type3_glyphs_are_not_grid_fitted() {
        let mut store = Store::new(Limits::default());
        let resources = square_type3(&mut store);
        let Some(Object::Dictionary(fonts)) = resources.get(b"Font").cloned() else { unreachable!() };
        let Some(Object::Dictionary(mut font)) = fonts.get(b"F").cloned() else { unreachable!() };
        // A glyph that is a one-pixel stencil, as a bitmap font's are.
        let glyph = stream(&mut store, Dictionary::new(), b"1000 0 0 0 1 1 d1 BI /W 1 /H 1 /IM true ID \x80 EI");
        let procs = Dictionary::from_iter([(Name::from(b"square"), Object::Reference(glyph))]);
        font.insert(b"CharProcs", Object::Dictionary(procs));
        let fonts = Dictionary::from_iter([(Name::from(b"F"), Object::Dictionary(font))]);
        let resources = Dictionary::from_iter([(Name::from(b"Font"), Object::Dictionary(fonts))]);
        let data = b"BT /F 10 Tf (A) Tj ET BI /W 1 /H 1 /IM true ID \x80 EI";
        let contents = stream(&mut store, Dictionary::new(), data);
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        assert_eq!(recorder.grid_fits, [false, true]);
    }

    #[test]
    fn test_pattern_in_type3_glyph_lies_in_text_space() {
        let mut store = Store::new(Limits::default());
        let mut resources = square_type3(&mut store);
        let Some(Object::Dictionary(patterns)) = axial_pattern().get(b"Pattern").cloned() else { unreachable!() };
        resources.insert(b"Pattern", Object::Dictionary(patterns));
        let contents = stream(&mut store, Dictionary::new(), b"/Pattern cs /P scn BT /F 10 Tf (A) Tj ET");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        // Not scaled down by the glyph's 10/1000 to the em.
        let shadings: Vec<_> = recorder.events.iter().filter(|event| matches!(event, Event::Shading(_))).collect();
        assert_eq!(shadings, [&Event::Shading(Transform::IDENTITY)]);
    }

    #[test]
    fn test_pattern_set_outside_a_type3_glyph_fills_inside_it() {
        // The font has resources of its own, without the pattern; the
        // color was set where the page's resources name it.
        let mut store = Store::new(Limits::default());
        let mut resources = square_type3(&mut store);
        let Some(Object::Dictionary(fonts)) = resources.get(b"Font").cloned() else { unreachable!() };
        let Some(Object::Dictionary(mut font)) = fonts.get(b"F").cloned() else { unreachable!() };
        font.insert(b"Resources", Object::Dictionary(Dictionary::new()));
        resources
            .insert(b"Font", Object::Dictionary(Dictionary::from_iter([(Name::from(b"F"), Object::Dictionary(font))])));
        let Some(Object::Dictionary(patterns)) = axial_pattern().get(b"Pattern").cloned() else { unreachable!() };
        resources.insert(b"Pattern", Object::Dictionary(patterns));
        let contents = stream(&mut store, Dictionary::new(), b"/Pattern cs /P scn BT /F 10 Tf (A) Tj ET");
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        assert!(recorder.events.iter().any(|event| matches!(event, Event::Shading(_))), "{:?}", recorder.events);
    }

    #[test]
    fn test_layer_turned_off_hides_its_content() {
        let mut store = Store::new(Limits::default());
        let group = |store: &mut Store| {
            store.insert(Object::Dictionary(Dictionary::from_iter([(
                Name::from(b"Type"),
                Object::Name(Name::from(b"OCG")),
            )])))
        };
        let (off, on) = (group(&mut store), group(&mut store));
        let config = Dictionary::from_iter([(Name::from(b"OFF"), Object::Array(vec![Object::Reference(off)]))]);
        let properties = Dictionary::from_iter([
            (Name::from(b"D"), Object::Dictionary(config)),
            (Name::from(b"OCGs"), Object::Array(vec![Object::Reference(off), Object::Reference(on)])),
        ]);
        let catalog = store.insert(Object::Dictionary(Dictionary::from_iter([(
            Name::from(b"OCProperties"),
            Object::Dictionary(properties),
        )])));
        store.set_trailer_key(b"Root", Object::Reference(catalog));
        // A form whose membership needs the hidden layer is skipped too,
        // though it names its groups `/OCGs`, not `/OCs`.
        let membership = Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"OCMD"))),
            (Name::from(b"OCGs"), Object::Reference(off)),
        ]);
        let mut tagged = form_dict(true);
        tagged.insert(b"OC", Object::Dictionary(membership));
        let form = stream(&mut store, tagged, b"0 0 1 1 re f");
        let contents = stream(
            &mut store,
            Dictionary::new(),
            b"/OC /Off BDC 0 0 1 1 re f EMC /OC /On BDC 1 0 0 rg 0 0 1 1 re f EMC /Form Do",
        );
        let resources = Dictionary::from_iter([
            (
                Name::from(b"Properties"),
                Object::Dictionary(Dictionary::from_iter([
                    (Name::from(b"Off"), Object::Reference(off)),
                    (Name::from(b"On"), Object::Reference(on)),
                ])),
            ),
            (
                Name::from(b"XObject"),
                Object::Dictionary(Dictionary::from_iter([(Name::from(b"Form"), Object::Reference(form))])),
            ),
        ]);
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        assert_eq!(recorder.events, [Event::Fill { color: [1.0, 0.0, 0.0], transform: Transform::IDENTITY }]);
    }

    #[test]
    fn test_view_state_outranks_the_default_configuration() {
        let mut store = Store::new(Limits::default());
        let group = |store: &mut Store, state: &[u8]| {
            let view = Dictionary::from_iter([(Name::from(b"ViewState"), Object::Name(Name::from(state)))]);
            let usage = Dictionary::from_iter([(Name::from(b"View"), Object::Dictionary(view))]);
            store.insert(Object::Dictionary(Dictionary::from_iter([
                (Name::from(b"Type"), Object::Name(Name::from(b"OCG"))),
                (Name::from(b"Usage"), Object::Dictionary(usage)),
            ])))
        };
        let (hidden, shown) = (group(&mut store, b"OFF"), group(&mut store, b"ON"));
        let config = Dictionary::from_iter([
            (Name::from(b"OFF"), Object::Array(vec![Object::Reference(shown)])),
            (Name::from(b"ON"), Object::Array(vec![Object::Reference(hidden)])),
        ]);
        let properties = Dictionary::from_iter([
            (Name::from(b"D"), Object::Dictionary(config)),
            (Name::from(b"OCGs"), Object::Array(vec![Object::Reference(hidden), Object::Reference(shown)])),
        ]);
        let catalog = store.insert(Object::Dictionary(Dictionary::from_iter([(
            Name::from(b"OCProperties"),
            Object::Dictionary(properties),
        )])));
        store.set_trailer_key(b"Root", Object::Reference(catalog));
        let contents = stream(
            &mut store,
            Dictionary::new(),
            b"/OC /Hidden BDC 0 0 1 1 re f EMC /OC /Shown BDC 1 0 0 rg 0 0 1 1 re f EMC",
        );
        let resources = Dictionary::from_iter([(
            Name::from(b"Properties"),
            Object::Dictionary(Dictionary::from_iter([
                (Name::from(b"Hidden"), Object::Reference(hidden)),
                (Name::from(b"Shown"), Object::Reference(shown)),
            ])),
        )]);
        let (result, recorder) = draw(&store, contents, resources);
        result.unwrap();
        assert_eq!(recorder.events, [Event::Fill { color: [1.0, 0.0, 0.0], transform: Transform::IDENTITY }]);
    }

    #[test]
    fn test_annotation_appearance_is_fitted_to_its_rect() {
        let mut store = Store::new(Limits::default());
        let mut appearance_dict = form_dict(false);
        appearance_dict.insert(b"BBox", Object::Array([0, 0, 1, 1].map(Object::Integer).to_vec()));
        let appearance = stream(&mut store, appearance_dict, b"0 0 1 1 re f");
        let annotation = |flags: i64| {
            let appearances = Dictionary::from_iter([(Name::from(b"N"), Object::Reference(appearance))]);
            Object::Dictionary(Dictionary::from_iter([
                (Name::from(b"AP"), Object::Dictionary(appearances)),
                (Name::from(b"F"), Object::Integer(flags)),
                (Name::from(b"Rect"), Object::Array([10, 20, 30, 60].map(Object::Integer).to_vec())),
            ]))
        };
        let contents = stream(&mut store, Dictionary::new(), b"");
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            // The second annotation is hidden.
            (Name::from(b"Annots"), Object::Array(vec![annotation(0), annotation(ANNOTATION_HIDDEN)])),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let mut recorder = Recorder::default();
        assert_eq!(draw_page(&store, &page, Transform::IDENTITY, &mut recorder).unwrap(), ControlFlow::Continue(()));
        let fitted = Transform { a: 20.0, b: 0.0, c: 0.0, d: 40.0, e: 10.0, f: 20.0 };
        assert_eq!(
            recorder.events,
            [Event::PushClip, Event::Fill { color: [0.0; 3], transform: fitted }, Event::PopClip]
        );
    }

    #[test]
    fn test_form_that_draws_itself_stops() {
        let mut store = Store::new(Limits::default());
        let id = store.insert(Object::Null);
        let mut dict = form_dict(false);
        dict.insert(b"Resources", Object::Dictionary(xobjects(b"X", id)));
        store.update(id, Object::Stream(Stream::new(dict, b"0 0 1 1 re f /X Do".to_vec())));
        let contents = stream(&mut store, Dictionary::new(), b"/X Do");
        let (result, recorder) = draw(&store, contents, xobjects(b"X", id));
        result.unwrap();
        assert_eq!(recorder.events.len(), 1);
        assert!(matches!(store.warnings().as_slice(), [Warning::Content(_)]));
    }

    #[test]
    fn test_operator_limit_stops_the_page() {
        let mut store = Store::new(Limits::default().with_max_operators(3));
        let contents = stream(&mut store, Dictionary::new(), b"q Q q Q");
        let (result, _) = draw(&store, contents, Dictionary::new());
        assert!(matches!(result, Err(Error::Limit(exceeded)) if exceeded.kind == LimitKind::Operators));
    }

    #[test]
    fn test_page_whose_every_operator_warns_keeps_one_warning() {
        let mut store = Store::new(Limits::default());
        let text = "(x) Tj ".repeat(2000);
        let contents = stream(&mut store, Dictionary::new(), text.as_bytes());
        let (result, _) = draw(&store, contents, Dictionary::new());
        result.unwrap();
        assert_eq!(store.warnings().len(), 1);
        assert_eq!(store.omitted_warnings(), 1999);
    }

    #[test]
    fn test_form_depth_limit_comes_from_the_limits() {
        let mut store = Store::new(Limits::default().with_max_form_depth(2));
        let fill = stream(&mut store, form_dict(true), b"0 0 1 1 re f");
        let mut inner = form_dict(true);
        inner.insert(b"Resources", Object::Dictionary(xobjects(b"X", fill)));
        let inner_id = store.insert(Object::Stream(Stream::new(inner, b"/X Do".to_vec())));
        let mut outer = form_dict(true);
        outer.insert(b"Resources", Object::Dictionary(xobjects(b"X", inner_id)));
        let outer_id = store.insert(Object::Stream(Stream::new(outer, b"/X Do".to_vec())));
        let contents = stream(&mut store, Dictionary::new(), b"/X Do");
        let (result, recorder) = draw(&store, contents, xobjects(b"X", outer_id));
        result.unwrap();
        // The third form is past the depth of 2, so the fill in it never
        // reaches the device; the two clips are the outer forms' boxes.
        assert!(!recorder.events.iter().any(|event| matches!(event, Event::Fill { .. })));
        assert!(matches!(store.warnings().as_slice(), [Warning::Content(_)]));
    }

    #[test]
    fn test_page_decoded_budget_stops_the_page() {
        let mut store = Store::new(Limits::default().with_max_page_decoded_bytes(10));
        let contents = stream(&mut store, Dictionary::new(), b"0 0 1 1 re f");
        let (result, _) = draw(&store, contents, Dictionary::new());
        assert!(matches!(result, Err(Error::Limit(exceeded)) if exceeded.kind == LimitKind::PageDecodedSize));
    }

    #[test]
    fn test_page_pays_for_a_font_another_page_read() {
        let content = b"BT /F1 12 Tf (H) Tj ET";
        let budget = u64::try_from(content.len() + 8).unwrap();
        let mut store = Store::new(Limits::default().with_max_page_decoded_bytes(budget));
        let map = stream(&mut store, Dictionary::new(), &[b' '; 64]);
        let font = helvetica(vec![(b"ToUnicode", Object::Reference(map))]);
        let font = font.get(b"Font").and_then(|fonts| fonts.as_dict().ok()?.get(b"F1")).unwrap().clone();
        // By reference, as only an object is kept between pages.
        let font = Object::Reference(store.insert(font));
        let fonts = Dictionary::from_iter([(Name::from(b"F1"), font)]);
        let resources = Dictionary::from_iter([(Name::from(b"Font"), Object::Dictionary(fonts))]);
        let contents = stream(&mut store, Dictionary::new(), content);
        for page in 0..2 {
            let recorder = Recorder { glyphs: true, ..Recorder::default() };
            let (_, recorder) = draw_with(&store, contents, resources.clone(), recorder);
            assert_eq!(recorder.glyph_facts, [], "page {page}");
        }
    }

    #[test]
    fn test_page_decoded_budget_counts_the_fonts_and_then_decodes_nothing() {
        let content = b"BT /F1 12 Tf (H) Tj /F2 12 Tf (H) Tj ET";
        let budget = content.len() + 8;
        let mut store = Store::new(Limits::default().with_max_page_decoded_bytes(u64::try_from(budget).unwrap()));
        // The first font's map takes the page past its budget; the second
        // font's map would fail to inflate, were it decoded.
        let map = stream(&mut store, Dictionary::new(), &[b' '; 64]);
        let flate = Dictionary::from_iter([(Name::from(b"Filter"), Object::Name(Name::from(b"FlateDecode")))]);
        let broken = stream(&mut store, flate, b"not deflate");
        let mut fonts = Dictionary::new();
        for (name, map) in [(&b"F1"[..], map), (b"F2", broken)] {
            let font = helvetica(vec![(b"ToUnicode", Object::Reference(map))]);
            let font = font.get(b"Font").and_then(|fonts| fonts.as_dict().ok()?.get(b"F1")).unwrap().clone();
            fonts.insert(name, font);
        }
        let resources = Dictionary::from_iter([(Name::from(b"Font"), Object::Dictionary(fonts))]);
        let contents = stream(&mut store, Dictionary::new(), content);
        let recorder = Recorder { glyphs: true, ..Recorder::default() };
        let (result, recorder) = draw_with(&store, contents, resources, recorder);
        result.unwrap();
        assert_eq!(recorder.glyph_facts, []);
        let limit = LimitExceeded { kind: LimitKind::PageDecodedSize, limit: u64::try_from(budget).unwrap() };
        let over = Warning::Content(Error::Limit(limit).to_string());
        assert_eq!(store.warnings().iter().filter(|warning| **warning == over).count(), 2, "{:?}", store.warnings());
    }

    #[test]
    fn test_glyph_device_receives_codes_and_their_unicode_without_outlines() {
        let mut store = Store::new(Limits::default());
        // `/ToUnicode` says H is X; i comes from its glyph name.
        let map = stream(&mut store, Dictionary::new(), b"1 beginbfchar <48> <0058> endbfchar");
        let resources = helvetica(vec![(b"ToUnicode", Object::Reference(map))]);
        let contents = stream(&mut store, Dictionary::new(), b"BT /F1 12 Tf 10 20 Td (Hi) Tj ET");
        let (result, recorder) =
            draw_with(&store, contents, resources, Recorder { glyphs: true, ..Recorder::default() });
        result.unwrap();
        // Helvetica's H is 722 thousandths of the em, so i starts that
        // much of 12 points on, worked out as the interpreter does.
        let after_h = (722.0 * 0.001) * 12.0 + 10.0;
        let glyph = |code, x, unicode: &str| Event::Glyph {
            code,
            origin: Point { x, y: 20.0 },
            unicode: Some(unicode.to_owned()),
        };
        assert_eq!(recorder.events, [glyph(72, 10.0, "X"), glyph(105, after_h, "i")]);
    }

    #[test]
    fn test_device_that_stops_ends_the_page_with_its_clips_closed() {
        let mut store = Store::new(Limits::default());
        let data = b"q 0 0 9 9 re W n BT /F1 12 Tf (Hi) Tj ET Q 0 0 1 1 re f";
        let contents = stream(&mut store, Dictionary::new(), data);
        let recorder = Recorder { glyphs: true, stops: true, ..Recorder::default() };
        let (result, recorder) = draw_flow(&store, contents, helvetica(Vec::new()), recorder);
        assert_eq!(result.unwrap(), ControlFlow::Break(()));
        // One glyph, not two, and nothing after the string; the clip closes.
        let glyph = Event::Glyph { code: 72, origin: Point { x: 0.0, y: 0.0 }, unicode: Some("H".to_owned()) };
        assert_eq!(recorder.events, [Event::PushClip, glyph, Event::PopClip]);
    }

    #[test]
    fn test_device_that_stops_inside_a_form_closes_the_form() {
        let mut store = Store::new(Limits::default());
        let form = stream(&mut store, form_dict(true), b"0 0 1 1 re f 0 0 2 2 re f");
        let contents = stream(&mut store, Dictionary::new(), b"/X Do 0 0 3 3 re f");
        let recorder = Recorder { stops: true, ..Recorder::default() };
        let (result, recorder) = draw_flow(&store, contents, xobjects(b"X", form), recorder);
        assert_eq!(result.unwrap(), ControlFlow::Break(()));
        let fill = Event::Fill { color: [0.0; 3], transform: Transform::IDENTITY };
        assert_eq!(recorder.events, [Event::PushClip, fill, Event::PopClip]);
    }

    #[test]
    fn test_glyph_carries_its_color_visibility_and_marked_content_id() {
        let mut store = Store::new(Limits::default());
        let data =
            b"/P <</MCID 7>> BDC /Span BDC 1 0 0 rg BT /F1 12 Tf (H) Tj 3 Tr (i) Tj ET EMC EMC BT /F1 12 Tf (H) Tj ET";
        let contents = stream(&mut store, Dictionary::new(), data);
        let recorder = Recorder { glyphs: true, ..Recorder::default() };
        let (result, recorder) = draw_with(&store, contents, helvetica(Vec::new()), recorder);
        result.unwrap();
        let red = [1.0, 0.0, 0.0];
        assert_eq!(
            recorder.glyph_facts,
            [
                // The id comes from the innermost sequence that has one.
                GlyphFacts { color: red, mcid: Some(7), visible: true },
                // Render mode 3 paints nothing.
                GlyphFacts { color: red, mcid: Some(7), visible: false },
                GlyphFacts { color: red, mcid: None, visible: false },
            ]
        );
    }

    #[test]
    fn test_device_that_takes_no_images_has_none_decoded() {
        let mut store = Store::new(Limits::default());
        let dict = Dictionary::from_iter([
            (Name::from(b"BitsPerComponent"), Object::Integer(8)),
            (Name::from(b"ColorSpace"), Object::Name(Name::from(b"DeviceRGB"))),
            (Name::from(b"Height"), Object::Integer(1)),
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Image"))),
            (Name::from(b"Width"), Object::Integer(1)),
        ]);
        let image = stream(&mut store, dict, &[255, 0, 0]);
        let contents = stream(&mut store, Dictionary::new(), b"q 10 0 0 10 0 0 cm /Im0 Do Q");
        let (result, recorder) = draw_with(
            &store,
            contents,
            xobjects(b"Im0", image),
            Recorder { skips_images: true, ..Recorder::default() },
        );
        result.unwrap();
        assert!(!recorder.events.iter().any(|event| matches!(event, Event::Image(_))));
    }

    #[test]
    fn test_damaged_image_is_decoded_once() {
        let mut store = Store::new(Limits::default());
        let dict = Dictionary::from_iter([
            (Name::from(b"Filter"), Object::Name(Name::from(b"JPXDecode"))),
            (Name::from(b"Height"), Object::Integer(1)),
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Image"))),
            (Name::from(b"Width"), Object::Integer(1)),
        ]);
        let image = stream(&mut store, dict, b"no image");
        let contents = stream(&mut store, Dictionary::new(), b"/Im0 Do /Im0 Do /Im0 Do");
        let (result, _) = draw(&store, contents, xobjects(b"Im0", image));
        result.unwrap();
        // A warning repeated is kept once.
        let warnings: Vec<_> = store.warnings().iter().map(ToString::to_string).collect();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[1].contains("did not decode before"), "{warnings:?}");
    }

    #[test]
    fn test_short_curves_replicate_the_right_point() {
        let mut store = Store::new(Limits::default());
        let contents = stream(&mut store, Dictionary::new(), b"1 1 m 2 2 3 3 v 4 4 5 5 y S");
        let (result, recorder) = draw(&store, contents, Dictionary::new());
        result.unwrap();
        let point = |x, y| Point { x, y };
        assert_eq!(
            recorder.paths[0].elements()[1..],
            [
                PathElement::CurveTo(Curve {
                    control1: point(1.0, 1.0),
                    control2: point(2.0, 2.0),
                    end: point(3.0, 3.0)
                }),
                PathElement::CurveTo(Curve {
                    control1: point(4.0, 4.0),
                    control2: point(5.0, 5.0),
                    end: point(5.0, 5.0)
                }),
            ]
        );
    }
}
