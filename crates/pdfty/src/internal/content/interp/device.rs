//! What the interpreter asks a device to draw, and what it needs drawn:
//! a device that takes no images has none decoded for it, one that takes
//! glyphs receives their codes and Unicode instead of their outlines.

use std::ops::ControlFlow;

use crate::internal::content::color::Rgba;
use crate::internal::content::font::{Code, Font};
use crate::internal::content::image::RgbaImage;
use crate::internal::content::interp::path::Path;
use crate::internal::content::ops::{DashPattern, Point, Rectangle, Transform};
use crate::internal::content::shading::Shading;

// ========================================================================
// Constants
// ========================================================================

const DEFAULT_MITER_LIMIT: f32 = 10.0;

// ========================================================================
// Data Structures
// ========================================================================

/// How a group's colors combine with what lies below, ISO 32000-2,
/// 11.3.5.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    /// The group's hue and saturation with the luminosity below.
    Color,
    /// Darkens what lies below to reflect the group.
    ColorBurn,
    /// Brightens what lies below to reflect the group.
    ColorDodge,
    /// The darker of the two, per channel.
    Darken,
    /// The difference of the two, per channel.
    Difference,
    /// Like `Difference`, with lower contrast.
    Exclusion,
    /// `Multiply` or `Screen`, by the group's color.
    HardLight,
    /// The group's hue with the saturation and luminosity below.
    Hue,
    /// The lighter of the two, per channel.
    Lighten,
    /// The group's luminosity with the hue and saturation below.
    Luminosity,
    /// The product of the two, which darkens.
    Multiply,
    /// The group's color replaces what lies below.
    #[default]
    Normal,
    /// `Multiply` or `Screen`, by the color below.
    Overlay,
    /// The group's saturation with the hue and luminosity below.
    Saturation,
    /// The inverse of the product of the inverses, which lightens.
    Screen,
    /// A softer `HardLight`.
    SoftLight,
}

/// A path to clip to.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct ClipPath<'a> {
    /// The path, in user space.
    pub path: &'a Path,
    /// Which points the path encloses.
    pub rule: FillRule,
    /// From the path's user space to device space.
    pub transform: Transform,
}

/// An image to paint.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct DrawImage<'a> {
    /// The opacity the whole image is painted with.
    pub alpha: f32,
    /// Whether the image's edges snap out to whole device pixels, as they
    /// do everywhere but in a Type 3 glyph.
    pub grid_fit: bool,
    /// The pixels, already masked.
    pub image: &'a RgbaImage,
    /// Whether each row the image's dictionary gives covers one device
    /// row, but for rounding: MuPDF paints such an image as it is, and
    /// scales any other first, which fits its edges to pixels differently.
    pub one_row_a_pixel: bool,
    /// From the unit square, where the image lies with its top row at
    /// y = 1, to device space: the CTM it was drawn with, which a device
    /// fitting its edges to pixels fits before the
    /// division into pixels adds its rounding.
    pub placement: Transform,
    /// From image space, where pixel (x, y) covers x..x+1 and y..y+1 with
    /// row 0 at the top, to device space.
    pub transform: Transform,
}

/// A path to fill.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct FillPath<'a> {
    /// The color to paint with.
    pub color: Rgba,
    /// The path, in user space.
    pub path: &'a Path,
    /// Which points the path encloses.
    pub rule: FillRule,
    /// From the path's user space to device space.
    pub transform: Transform,
}

/// A shading to paint.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct FillShading<'a> {
    /// The opacity to paint with.
    pub alpha: f32,
    /// The area to paint, or `None` for everything inside the clip.
    pub area: Option<ClipPath<'a>>,
    /// The gradient.
    pub shading: &'a Shading,
    /// From shading space to device space.
    pub transform: Transform,
}

/// A glyph of text shown on the page, for a device that takes glyphs.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct ShowGlyph<'a> {
    /// How far the pen moves past the glyph, in text space, before
    /// spacing and scaling.
    pub advance: f32,
    /// The glyph's code in the font.
    pub code: Code,
    /// The color the glyph paints with: the fill color, or the stroke
    /// color for text that is only stroked.
    pub color: Rgba,
    /// Whether an earlier glyph said this one's text: the two are shown
    /// inside the same marked content with an `/ActualText`.
    pub continues_text: bool,
    /// The font showing the glyph.
    pub font: &'a Font,
    /// The marked-content id of the innermost marked content around the
    /// glyph that has one, which ties it to the structure tree.
    pub mcid: Option<u32>,
    /// Where the glyph's origin lies, in device space: the pen's
    /// position, moved for a glyph that hangs from it.
    pub origin: Point,
    /// From text space, where `advance` is measured, to device space: the
    /// text rendering matrix, with the font size and rise applied.
    pub transform: Transform,
    /// What the glyph says, from `/ToUnicode` or its glyph name, if
    /// either tells. Inside marked content with an `/ActualText`, the
    /// first glyph says all of that text and the others say nothing.
    pub unicode: Option<&'a str>,
    /// Whether the glyph paints anything: false for invisible text, such
    /// as the text layer over a scanned page.
    pub visible: bool,
}

/// A layer that drawing composites into before it reaches the canvas.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Group {
    /// The opacity the whole group is composited with.
    pub alpha: f32,
    /// The device box outside which nothing the group draws shows, if it
    /// has one.
    pub area: Option<Rectangle>,
    /// How the group combines with what lies below.
    pub blend: BlendMode,
    /// Whether the group's contents may use a blend mode other than
    /// Normal, so that what they blend with matters. Otherwise the group
    /// composites the same whether or not it is isolated.
    pub blends: bool,
    /// Whether the group starts out transparent, rather than from what
    /// lies below it, which its blending contents then mix with.
    pub isolated: bool,
    /// A soft mask the group is composited through.
    pub mask: Option<MaskId>,
    /// Whether the group holds one object, such as a path or a string of
    /// text, whose parts do not overlap: then a device may blend each draw
    /// on its own instead of compositing a layer.
    pub single: bool,
}

/// A soft mask a device rendered, from [`Device::end_mask`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaskId(usize);

/// Which channel of a mask's drawing becomes the mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskKind {
    /// The drawing's alpha.
    Alpha,
    /// The drawing's luminosity, over an opaque backdrop.
    Luminosity,
}

/// A tiling pattern's cell, drawn once and pasted at every tile, from
/// [`Device::end_tile`]. A copy's offset is truncated to
/// whole pixels, so every copy keeps the cell's antialiasing.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct TileFill<'a> {
    /// What the pattern fills.
    pub area: ClipPath<'a>,
    /// The copies that may reach the area.
    pub grid: TileGrid,
    /// Where the cell canvas's top left pixel lies, in device pixels.
    pub origin: Point,
    /// The device offset from one copy to the next, along the pattern's
    /// horizontal axis and then its vertical one.
    pub steps: [Point; 2],
}

/// The copies of a tiling pattern's cell a fill covers: the first and last
/// along each pattern axis, counted in steps from the cell as drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileGrid {
    /// Along the horizontal axis.
    pub columns: [i32; 2],
    /// Along the vertical axis.
    pub rows: [i32; 2],
}

/// The size of a tiling pattern's cell canvas, from
/// [`Device::begin_tile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TileStart {
    /// In pixels.
    pub height: u16,
    /// In pixels.
    pub width: u16,
}

/// The start of a soft mask's drawing.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct MaskStart {
    /// The device box of the mask's group, outside which nothing it draws
    /// shows, if it has one.
    pub area: Option<Rectangle>,
    /// The color the mask canvas starts as, for a luminosity mask.
    pub backdrop: Rgba,
    /// Which channel becomes the mask.
    pub kind: MaskKind,
}

/// Which points a path encloses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    /// A point is inside if a ray from it crosses the path an odd number of times.
    EvenOdd,
    /// A point is inside unless the path winds around it zero times.
    NonZero,
}

/// How the ends of open subpaths are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineCap {
    /// Squared off at the end.
    Butt,
    /// Ended with a half circle.
    Round,
    /// Extends past the end by half the line width.
    Square,
}

/// How corners between segments are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineJoin {
    /// Cut off flat.
    Bevel,
    /// Extended to a point.
    Miter,
    /// Rounded.
    Round,
}

/// A path to stroke.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct StrokePath<'a> {
    /// The color to paint with.
    pub color: Rgba,
    /// The path, in user space.
    pub path: &'a Path,
    /// The line parameters.
    pub style: &'a StrokeStyle,
    /// From the path's user space to device space; the line width is in
    /// user space too.
    pub transform: Transform,
}

/// The line parameters of the graphics state.
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeStyle {
    /// How open subpath ends are drawn.
    pub cap: LineCap,
    /// The dash pattern.
    pub dash: DashPattern,
    /// How corners are drawn.
    pub join: LineJoin,
    /// How long a miter join may get, relative to the line width, before it is beveled.
    pub miter_limit: f32,
    /// In user space; 0 asks for the thinnest line the device can draw.
    pub width: f32,
}

// ========================================================================
// Traits
// ========================================================================

/// Receives what a page draws, in drawing order.
///
/// Every method has a default that ignores the call, so a device
/// implements only what it needs. Clips nest: each `push_clip` is matched by
/// one `pop_clip` before the page ends.
///
/// A method that paints returns [`ControlFlow::Break`] to stop the page,
/// as a device that has found what it looks for or run out of room does:
/// the interpreter runs nothing more, still closes every clip, group and
/// canvas it opened, and returns the break from [`draw_page`].
///
/// [`draw_page`]: crate::internal::content::interp::draw_page
pub trait Device {
    /// Fills a path.
    fn fill_path(&mut self, fill: &FillPath<'_>) -> ControlFlow<()> {
        let _ = fill;
        ControlFlow::Continue(())
    }

    /// Strokes a path.
    fn stroke_path(&mut self, stroke: &StrokePath<'_>) -> ControlFlow<()> {
        let _ = stroke;
        ControlFlow::Continue(())
    }

    /// Whether the device draws paths. One that draws neither paths nor
    /// anything else but takes glyphs is not shown a tiling pattern's cell
    /// again once it has turned out to hold no text.
    fn supports_paths(&self) -> bool {
        true
    }

    /// Whether the device takes glyphs one by one through
    /// [`show_glyph`](Self::show_glyph), with their codes and Unicode.
    fn supports_glyphs(&self) -> bool {
        false
    }

    /// Shows one glyph of text, hidden layers excepted, whether or not
    /// the text paints anything.
    fn show_glyph(&mut self, glyph: &ShowGlyph<'_>) -> ControlFlow<()> {
        let _ = glyph;
        ControlFlow::Continue(())
    }

    /// Whether the device draws glyph outlines, as paths, strokes and
    /// clips, and runs Type 3 glyph procedures. A device that takes glyphs
    /// and not outlines never has one loaded.
    fn supports_outlines(&self) -> bool {
        true
    }

    /// Whether something drawn in `area`, a box of device space, may show
    /// where drawing goes now. The interpreter decodes no image, and
    /// runs no copy of a tiling pattern's cell, of which nothing would.
    fn may_show(&self, area: Rectangle) -> bool {
        let _ = area;
        true
    }

    /// Whether the device draws soft masks. The interpreter only calls
    /// [`begin_mask`](Self::begin_mask) on a device that does.
    fn supports_masks(&self) -> bool {
        false
    }

    /// Sends drawing to a new mask canvas until [`end_mask`](Self::end_mask).
    fn begin_mask(&mut self, start: &MaskStart) {
        let _ = start;
    }

    /// Finishes the newest mask canvas and returns it as a mask.
    fn end_mask(&mut self) -> Option<MaskId> {
        None
    }

    /// Whether mask `id`, finished earlier, serves again where drawing
    /// shows now. A device that renders a mask only where the clips let
    /// it show says no once they reach further.
    fn reuses_mask(&self, id: MaskId) -> bool {
        let _ = id;
        true
    }

    /// Sends drawing to a new transparent canvas of `start`'s size, whose
    /// pixel (0, 0) is device space's origin, until
    /// [`end_tile`](Self::end_tile). Returns `false` if the device cannot,
    /// and then the cell is drawn at every tile instead.
    fn begin_tile(&mut self, start: &TileStart) -> bool {
        let _ = start;
        false
    }

    /// Finishes the newest cell canvas and fills `fill`'s area with its
    /// copies.
    fn end_tile(&mut self, fill: &TileFill<'_>) -> ControlFlow<()> {
        let _ = fill;
        ControlFlow::Continue(())
    }

    /// Composites drawing into a group until the matching `pop_group`.
    fn push_group(&mut self, group: &Group) {
        let _ = group;
    }

    /// Ends the newest group, compositing it below.
    fn pop_group(&mut self) {}

    /// Whether the device draws shadings. The interpreter reads none for
    /// one that does not, and calls [`fill_shading`](Self::fill_shading)
    /// on none.
    fn supports_shadings(&self) -> bool {
        true
    }

    /// Paints a shading.
    fn fill_shading(&mut self, fill: &FillShading<'_>) -> ControlFlow<()> {
        let _ = fill;
        ControlFlow::Continue(())
    }

    /// Whether the device draws images. The interpreter decodes none for
    /// one that does not, and calls [`draw_image`](Self::draw_image) on
    /// none.
    fn supports_images(&self) -> bool {
        true
    }

    /// Paints an image.
    fn draw_image(&mut self, image: &DrawImage<'_>) -> ControlFlow<()> {
        let _ = image;
        ControlFlow::Continue(())
    }

    /// Intersects the clip with a path until the matching `pop_clip`.
    fn push_clip(&mut self, clip: &ClipPath<'_>) {
        let _ = clip;
    }

    /// Intersects the clip with the area `stroke` would paint, until the
    /// matching `pop_clip`. The default clips to the path's inside, so a
    /// device that cannot outline strokes still balances its clips.
    fn push_stroke_clip(&mut self, stroke: &StrokePath<'_>) {
        self.push_clip(&ClipPath { path: stroke.path, rule: FillRule::NonZero, transform: stroke.transform });
    }

    /// Ends the newest clip.
    fn pop_clip(&mut self) {}
}

// ========================================================================
// ClipPath
// ========================================================================

impl<'a> ClipPath<'a> {
    /// A clip to `path`, in the user space `transform` takes to device
    /// space.
    #[must_use]
    pub fn new(path: &'a Path, rule: FillRule, transform: Transform) -> Self {
        Self { path, rule, transform }
    }
}

// ========================================================================
// FillShading
// ========================================================================

impl<'a> FillShading<'a> {
    /// `shading` painted with `alpha` over `area`, or everywhere inside the
    /// clip when `area` is `None`.
    #[must_use]
    pub fn new(shading: &'a Shading, area: Option<ClipPath<'a>>, alpha: f32, transform: Transform) -> Self {
        Self { alpha, area, shading, transform }
    }
}

// ========================================================================
// Group
// ========================================================================

impl Group {
    /// A group composited with `alpha` and `blend`, through `mask` if any;
    /// `single` when it holds one object whose parts do not overlap.
    #[must_use]
    pub fn new(alpha: f32, blend: BlendMode, mask: Option<MaskId>, single: bool) -> Self {
        Self { alpha, area: None, blend, blends: false, isolated: false, mask, single }
    }
}

// ========================================================================
// LineCap
// ========================================================================

impl LineCap {
    /// The cap for a `J` operand; an unknown style is butt.
    #[must_use]
    pub fn from_operand(style: i32) -> Self {
        match style {
            1 => Self::Round,
            2 => Self::Square,
            _ => Self::Butt,
        }
    }
}

// ========================================================================
// LineJoin
// ========================================================================

impl LineJoin {
    /// The join for a `j` operand; an unknown style is miter.
    #[must_use]
    pub fn from_operand(style: i32) -> Self {
        match style {
            1 => Self::Round,
            2 => Self::Bevel,
            _ => Self::Miter,
        }
    }
}

// ========================================================================
// StrokeStyle
// ========================================================================

impl Default for StrokeStyle {
    /// The graphics state's initial line parameters.
    fn default() -> Self {
        Self {
            cap: LineCap::Butt,
            dash: DashPattern { array: Vec::new(), phase: 0.0 },
            join: LineJoin::Miter,
            miter_limit: DEFAULT_MITER_LIMIT,
            width: 1.0,
        }
    }
}

// ========================================================================
// BlendMode
// ========================================================================

impl BlendMode {
    /// The mode a `/BM` name gives, or `None` for a name PDF does not
    /// define.
    #[must_use]
    pub fn from_name(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"Normal" | b"Compatible" => Self::Normal,
            b"Multiply" => Self::Multiply,
            b"Screen" => Self::Screen,
            b"Overlay" => Self::Overlay,
            b"Darken" => Self::Darken,
            b"Lighten" => Self::Lighten,
            b"ColorDodge" => Self::ColorDodge,
            b"ColorBurn" => Self::ColorBurn,
            b"HardLight" => Self::HardLight,
            b"SoftLight" => Self::SoftLight,
            b"Difference" => Self::Difference,
            b"Exclusion" => Self::Exclusion,
            b"Hue" => Self::Hue,
            b"Saturation" => Self::Saturation,
            b"Color" => Self::Color,
            b"Luminosity" => Self::Luminosity,
            _ => return None,
        })
    }
}

// ========================================================================
// MaskId
// ========================================================================

impl MaskId {
    /// The mask a device keeps at `index`.
    #[must_use]
    pub fn new(index: usize) -> Self {
        Self(index)
    }

    /// Where the device keeps the mask.
    #[must_use]
    pub fn index(self) -> usize {
        self.0
    }
}

// ========================================================================
// MaskStart
// ========================================================================

impl MaskStart {
    /// A mask of `kind` drawn over `backdrop`, inside `area` if given.
    #[must_use]
    pub fn new(area: Option<Rectangle>, backdrop: Rgba, kind: MaskKind) -> Self {
        Self { area, backdrop, kind }
    }
}
