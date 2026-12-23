//! Draws PDF pages to pixels.
//!
//! [`render_page`] runs a page through the interpreter of
//! the content layer into a [`Rasterizer`], a device over the `vello_cpu`
//! rasterizer, and returns the page as RGBA pixels.

use std::ops::ControlFlow;
use std::sync::Arc;

use crate::internal::content::color::{Plane, PlaneInks, Rgba, combine_planes};
use crate::internal::content::image::RgbaImage;
use crate::internal::content::image::samples::AxisWeights;
use crate::internal::content::interp::{
    BlendMode, ClipPath, Device, DrawImage, FillPath, FillRule, FillShading, Group, LineCap, LineJoin, MaskId,
    MaskKind, MaskStart, Path, PathElement, StrokePath, StrokeStyle, TileFill, TileStart, draw_page_on,
    page_overprints,
};
use crate::internal::content::ops::{Point, Rectangle, Transform};
use crate::internal::content::shading::{Axial, MeshVertex, OffsetVertex, Radial, Shading, ShadingGeometry};
use crate::internal::core::error::{Error, Result};
use crate::internal::core::error::{LimitExceeded, LimitKind};
use crate::internal::core::limits::Limits;
use crate::internal::core::model::{Page, Rect};
use crate::internal::core::store::Store;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::kurbo::{self, Affine, BezPath, Cap, Join, PathEl, Rect as KurboRect, Shape, Stroke};
use vello_cpu::peniko::{self, Compose, Extend, Fill, ImageAlphaType, ImageQuality, ImageSampler, Mix};
use vello_cpu::{
    Image, ImageSource, Mask, PixelMetadata, Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit,
};

// ========================================================================
// Constants
// ========================================================================

/// How far, in pixels, a corner may stray and still make a rectangle.
const RECT_EPSILON: f64 = 1e-3;
/// The corners of a rectangle.
const RECT_CORNERS: usize = 4;
/// How closely a rectangle's path follows it; its sides are exact.
const PATH_TOLERANCE: f64 = 0.1;

/// How many times its own span past an end an extended radial shading
/// reaches: so a circle that only an almost endless
/// extension would sweep through a point does not color it.
const RADIAL_EXTENT: f32 = 32000.0;

/// The weights of red, green and blue in a luminance mask.
const LUMA_RED: f32 = 0.2126;
const LUMA_GREEN: f32 = 0.7152;
const LUMA_BLUE: f32 = 0.0722;

/// Points per inch, the unit of default user space.
pub const POINTS_PER_INCH: f32 = 72.0;

/// Bytes per RGBA pixel.
const RGBA: usize = 4;

/// What a fresh canvas holds.
const TRANSPARENT: Rgba = Rgba { a: 0.0, b: 0.0, g: 0.0, r: 0.0 };

/// The rasterizer's widest and tallest pixmap.
const MAX_SIDE: u32 = u16::MAX as u32;

/// A page's pixel size is rounded after taking this off, so a page
/// 612 points wide at 150 dpi is 1275 pixels, not 1276.
const SIZE_EPSILON: f32 = 0.001;

/// A stroke thinner than this many device pixels is a hairline.
const HAIRLINE_PIXELS: f64 = 0.1;

/// How many device pixels wide a hairline is drawn: MuPDF covers about a
/// fifth of a pixel with one at any resolution, so it stays faint.
const HAIRLINE_WIDTH: f64 = 0.2;

/// The width of a full turn of `/Rotate`.
const FULL_TURN: u16 = 360;

/// The most dash pieces one stroke is cut into.
const MAX_DASHES: f64 = 100_000.0;

/// How far, in device pixels, a stroke's outline may stray from the true
/// one.
const STROKE_TOLERANCE: f64 = 0.1;

/// The tolerance, in device pixels, `vello_cpu` expands strokes at.
const VELLO_TOLERANCE: f64 = 0.25;

/// The largest enlargement an image is smoothed at; past it, its pixels
/// show as squares.
const MAX_SMOOTH_ENLARGEMENT: f32 = 2.0;

/// How close, in device pixels, an image edge must be to a pixel boundary
/// to count as on it, and how small a skew counts as none.
const GRID_FIT_EPSILON: f32 = 1.0e-3;

/// How far past a pixel boundary an image's far edge may lie and still be
/// fitted to it: a thousandth of a pixel, so an edge a rounding error past
/// a boundary does not widen the image by a whole pixel.
const GRID_FIT_FAR_EDGE_EPSILON: f32 = 1.0e-3;

/// How far, in device pixels, fitting an image to the grid may move its
/// edges, with room to spare.
const GRID_FIT_REACH: f32 = 2.0;

/// How far outside a mesh triangle, in its own barycentric terms, a pixel
/// center may lie and still be filled, so neighbors leave no seam.
const MESH_EDGE_SLACK: f32 = 1.0e-4;

/// Added before truncating to round to the nearest whole number.
const HALF: f32 = 0.5;

// ========================================================================
// Data Structures
// ========================================================================

/// How to draw a page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderOptions {
    /// What the page is drawn over.
    pub background: Rgba,
    /// Pixels per inch.
    pub dpi: f32,
}

/// Which part of a page to draw, and how: a tile of a page drawn large,
/// say.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// What the page is drawn over.
    pub background: Rgba,
    /// The part of the page to draw, in default user space.
    pub clip: Rect,
    /// Rows of the canvas.
    pub height: u32,
    /// From default user space, the space of the page's boxes, to pixels, y
    /// pointing down.
    pub transform: Transform,
    /// Pixels per row of the canvas.
    pub width: u32,
    /// The pixel column, as `transform` places them, that the canvas starts
    /// at.
    pub x: i32,
    /// The pixel row the canvas starts at.
    pub y: i32,
}

/// A drawn page: rows top to bottom, each pixel R, G, B, A, not
/// premultiplied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    /// Four bytes per pixel, `width * height` pixels.
    pub data: Vec<u8>,
    /// Rows.
    pub height: u32,
    /// Pixels per row.
    pub width: u32,
}

/// A device that rasterizes what the interpreter draws.
pub struct Rasterizer {
    /// The clips on `context`, innermost last. Pushing a clip costs as
    /// much as drawing, so a rectangle waits until something reaches
    /// outside it; the ones waiting are always the innermost.
    clips: Vec<Clip>,
    /// Where drawing goes: the page, or the newest mask, tile or group
    /// canvas.
    context: RenderContext,
    /// The groups open on `context` as `vello_cpu` layers, which must be
    /// closed before it is drawn out.
    context_layers: usize,
    /// The groups drawing on canvases of their own, innermost last.
    group_canvases: Vec<GroupCanvas>,
    /// Mask canvases being drawn, newest last, each with the context it
    /// interrupted.
    /// The canvas pixels each finished mask was rendered for, by
    /// [`MaskId`]: outside them it reads as 0.
    mask_areas: Vec<PixelBox>,
    /// The bytes of `masks` together.
    mask_bytes: usize,
    mask_canvases: Vec<MaskCanvas>,
    /// Masks finished, by [`MaskId`].
    masks: Vec<Mask>,
    /// Where `context`'s top left pixel lies on the canvas the interpreter
    /// draws to: a mask canvas covers only its group's box.
    origin: Origin,
    /// What tiling pattern cell canvases interrupted, newest last.
    tile_canvases: Vec<TileCanvas>,
    /// For each open group, innermost last.
    groups: Vec<OpenGroup>,
    /// The most bytes the open groups' layers may take, four per pixel of
    /// the canvas each. Past it a group is blended without a layer, so its
    /// contents mix with what lies below instead of being isolated; the
    /// first layer is always pushed.
    layer_budget: usize,
    /// The bytes of the layers the open groups pushed.
    layer_bytes: usize,
    /// The most bytes the finished masks may take, one per pixel of the
    /// canvas each. A page can make a fresh mask for every object it draws,
    /// so past it a mask is dropped and what it covers drawn unmasked; the
    /// first mask is always kept.
    mask_budget: usize,
}

/// An open group: one that only set a blend mode, and the mode it
/// replaced, one that pushed a layer of so many bytes, or one drawing on a
/// canvas of its own.
#[derive(Clone, Copy, Debug, PartialEq)]
enum OpenGroup {
    /// The group only set a blend mode; the one it replaced.
    Blend(peniko::BlendMode),
    /// The group draws on the newest of the group canvases.
    Canvas,
    /// The group pushed a layer of so many bytes.
    Layer(usize),
}

/// A group drawing on a canvas of its own, because its contents blend:
/// they must blend with what lies below the group, or with nothing if it
/// is isolated, which a layer on the canvas below cannot give them.
struct GroupCanvas {
    alpha: f32,
    /// What lay below the group's pixels when it began, premultiplied,
    /// which the canvas started as; none if the group is isolated.
    backdrop: Option<Arc<Pixmap>>,
    blend: peniko::BlendMode,
    /// The bytes of the group's pixels and backdrop, counted against the
    /// layers' budget.
    bytes: usize,
    mask: Option<MaskId>,
    outer: RenderContext,
    outer_clips: Vec<Clip>,
    outer_layers: usize,
    /// The canvas pixels the group can show in, the only ones drawn out.
    pixels: PixelBox,
}

/// A clip on a canvas.
#[derive(Clone, Copy, Debug)]
struct Clip {
    /// The device box the clip keeps drawing within.
    bounds: KurboRect,
    /// Whether the clip is a rectangle not pushed to the canvas yet.
    waiting: bool,
}

/// A soft mask being drawn.
struct MaskCanvas {
    /// The pixels of `outer` the mask canvas covers.
    drawn: PixelBox,
    outer: RenderContext,
    outer_clips: Vec<Clip>,
    outer_layers: usize,
    outer_origin: Origin,
    start: MaskStart,
    /// The pixels of `outer` the clips let show while the mask lasts.
    visible: PixelBox,
}

/// A box of whole canvas pixels, the right and bottom edges excluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PixelBox {
    bottom: u16,
    left: u16,
    right: u16,
    top: u16,
}

/// The canvas a tiling pattern cell interrupted.
struct TileCanvas {
    clips: Vec<Clip>,
    context: RenderContext,
    layers: usize,
    origin: Origin,
}

/// A pixel offset between canvases.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Origin {
    x: i32,
    y: i32,
}

/// A page's size in pixels and the matrix from its user space to them.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PageGeometry {
    height: u32,
    transform: Transform,
    width: u32,
}

// ========================================================================
// Traits
// ========================================================================

/// A mesh triangle's corner as the rasterizer blends it: where it lies,
/// and `N` values blended across the triangle.
trait MeshCorner<const N: usize> {
    /// Where, in shading space.
    fn point(&self) -> Point;

    /// The values the rasterizer blends, then shades.
    fn values(&self) -> [f32; N];
}

// ========================================================================
// Rendering
// ========================================================================

/// Draws `page` of `store`.
///
/// Fails if the page is too large to draw, or if the interpreter fails
/// (the operator limit, cancelling, or strict mode).
pub fn render_page(store: &Store, page: &Page, options: &RenderOptions) -> Result<Bitmap> {
    // The box common viewers show, so that pages line up with theirs.
    let crop = page.view_box(store)?;
    let rotation = page.rotation(store)?;
    #[expect(clippy::cast_possible_truncation, reason = "page geometry is f32")]
    let user_unit = page.user_unit(store)? as f32;
    let geometry = page_geometry(crop, rotation, options.dpi / POINTS_PER_INCH * user_unit)?;
    let PageGeometry { height, transform, width } = geometry;
    render_page_at(
        store,
        page,
        &Placement { background: options.background, clip: crop, height, transform, width, x: 0, y: 0 },
    )
}

/// Draws `page` of `store` as `placement` places it. Neither the page's
/// boxes nor its `/Rotate` and `/UserUnit` are applied: the clip and the
/// transform stand for them.
///
/// Tiles of one page fit together, and match the page drawn whole, when
/// they share its transform and differ in `x` and `y`: a transform moved by
/// each tile's place instead rounds a little differently. Fails as [`render_page`] does,
/// the canvas being what may be too large.
pub fn render_page_at(store: &Store, page: &Page, placement: &Placement) -> Result<Bitmap> {
    let pixels = u64::from(placement.width) * u64::from(placement.height);
    Limits::check(LimitKind::PagePixels, pixels, store.limits().max_page_pixels)?;
    if !page_overprints(store, page)? {
        return draw_pass(store, page, placement, placement.background, None);
    }
    // Overprinting, the page is drawn once on each plane, then the two are
    // combined.
    let on = |inks| draw_pass(store, page, placement, placement.background, Some(Plane { inks, through_rgb: false }));
    let (mut inks, black) = (on(PlaneInks::Process)?, on(PlaneInks::Black)?);
    for (pixel, black) in inks.data.as_chunks_mut::<RGBA>().0.iter_mut().zip(black.data.as_chunks::<RGBA>().0) {
        for (channel, &black) in pixel[..3].iter_mut().zip(&black[..3]) {
            *channel = combine_planes(*channel, black);
        }
    }
    Ok(inks)
}

/// Draws `page` once, as `placement` places it but over `background`, on
/// `plane` if given.
fn draw_pass(
    store: &Store,
    page: &Page,
    placement: &Placement,
    background: Rgba,
    plane: Option<Plane>,
) -> Result<Bitmap> {
    let mut rasterizer = Rasterizer::new(placement.width, placement.height, store.limits())?;
    rasterizer.origin = Origin { x: placement.x, y: placement.y };
    // Content outside the clip is not drawn.
    let crop = placement.clip;
    let mut crop_path = Path::default();
    #[expect(clippy::cast_possible_truncation, reason = "page geometry is f32")]
    crop_path.rectangle(Rectangle {
        height: (crop.y1 - crop.y0) as f32,
        width: (crop.x1 - crop.x0) as f32,
        x: crop.x0 as f32,
        y: crop.y0 as f32,
    });
    rasterizer.push_clip(&ClipPath::new(&crop_path, FillRule::NonZero, placement.transform));
    let drawn = draw_page_on(store, page, placement.transform, &mut rasterizer, plane);
    rasterizer.pop_clip();
    // The rasterizer paints everything, so it never stops a page early.
    let _: ControlFlow<()> = drawn?;
    let background = match plane {
        Some(plane) => {
            let [r, g, b] = plane.rgb([background.r, background.g, background.b]);
            Rgba { a: background.a, b, g, r }
        }
        None => background,
    };
    Ok(rasterizer.finish(background))
}

/// The pixel size of a crop box drawn at `scale` pixels per point after
/// `rotation`, and the matrix that maps the page there, y pointing down.
fn page_geometry(crop: Rect, rotation: u16, scale: f32) -> Result<PageGeometry> {
    #[expect(clippy::cast_possible_truncation, reason = "page geometry is f32")]
    let (x0, y0, x1, y1) = (crop.x0 as f32, crop.y0 as f32, crop.x1 as f32, crop.y1 as f32);
    let (width_points, height_points) = (x1 - x0, y1 - y0);
    let quarter_turns = (rotation % FULL_TURN) / 90;
    let (across, down) =
        if quarter_turns % 2 == 1 { (height_points, width_points) } else { (width_points, height_points) };
    let width = pixel_count(across * scale)?;
    let height = pixel_count(down * scale)?;
    let s = scale;
    let transform = match quarter_turns {
        1 => Transform { a: 0.0, b: s, c: s, d: 0.0, e: -y0 * s, f: -x0 * s },
        2 => Transform { a: -s, b: 0.0, c: 0.0, d: s, e: x1 * s, f: -y0 * s },
        3 => Transform { a: 0.0, b: -s, c: -s, d: 0.0, e: y1 * s, f: x1 * s },
        _ => Transform { a: s, b: 0.0, c: 0.0, d: -s, e: -x0 * s, f: y1 * s },
    };
    Ok(PageGeometry { height, transform, width })
}

fn pixel_count(length: f32) -> Result<u32> {
    let pixels = (length - SIZE_EPSILON).ceil().max(1.0);
    if !pixels.is_finite() || pixels > f32::from(u16::MAX) {
        return Err(Error::Limit(LimitExceeded { kind: LimitKind::ImageSize, limit: u64::from(MAX_SIDE) }));
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked to be 1..=MAX_SIDE")]
    Ok(pixels as u32)
}

// ========================================================================
// Rasterizer
// ========================================================================

impl Rasterizer {
    /// A transparent canvas of `width` by `height` pixels, its layers and
    /// masks held to the budgets in `limits`.
    pub fn new(width: u32, height: u32, limits: &Limits) -> Result<Self> {
        let budget = |bytes: u64| usize::try_from(bytes).unwrap_or(usize::MAX);
        let side = |pixels: u32| {
            u16::try_from(pixels)
                .map_err(|_| Error::Limit(LimitExceeded { kind: LimitKind::ImageSize, limit: u64::from(MAX_SIDE) }))
        };
        let context = RenderContext::new(side(width)?, side(height)?);
        Ok(Self {
            clips: Vec::new(),
            context,
            context_layers: 0,
            group_canvases: Vec::new(),
            groups: Vec::new(),
            layer_budget: budget(limits.max_layer_bytes),
            layer_bytes: 0,
            mask_areas: Vec::new(),
            mask_budget: budget(limits.max_mask_bytes),
            mask_bytes: 0,
            mask_canvases: Vec::new(),
            masks: Vec::new(),
            origin: Origin::default(),
            tile_canvases: Vec::new(),
        })
    }

    /// Rasterizes everything drawn so far over `background`.
    #[must_use]
    pub fn finish(mut self, background: Rgba) -> Bitmap {
        let pixmap = rasterize(&mut self.context, background);
        let (width, height) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
        Bitmap { data: pixmap.take_rgba8(ImageAlphaType::Alpha), height, width }
    }

    /// `transform`, which ends on the interpreter's canvas, ending on
    /// `context` instead.
    fn to_canvas(&self, transform: Transform) -> Transform {
        let [x, y] = self.origin.to_f32();
        let shift = Transform { e: -x, f: -y, ..Transform::IDENTITY };
        transform.then(shift)
    }

    /// Pushes the clips still waiting, unless all of them hold `reach`,
    /// the canvas box a drawing stays in; `None` reaches anywhere.
    fn apply_clips(&mut self, reach: Option<KurboRect>) {
        let waiting = self.clips.iter().position(|clip| clip.waiting).unwrap_or(self.clips.len());
        let inside = |clip: &KurboRect| {
            reach.is_some_and(|reach| {
                clip.x0 <= reach.x0 && clip.y0 <= reach.y0 && reach.x1 <= clip.x1 && reach.y1 <= clip.y1
            })
        };
        if self.clips[waiting..].iter().filter(|clip| clip.waiting).all(|clip| inside(&clip.bounds)) {
            return;
        }
        self.context.set_transform(Affine::IDENTITY);
        self.context.set_fill_rule(Fill::NonZero);
        for clip in &mut self.clips[waiting..] {
            if clip.waiting {
                clip.waiting = false;
                self.context.push_clip_path(&pixel_snapped(clip.bounds).to_path(PATH_TOLERANCE));
            }
        }
    }

    /// The device box that drawing into `area`, or anywhere without one,
    /// can show in after the clips.
    fn reach(&self, area: Option<&ClipPath<'_>>) -> Option<KurboRect> {
        let area = area
            .map(|area| affine(self.to_canvas(area.transform)).transform_rect_bbox(bez_path(area.path).control_box()));
        let clipped = self.clips.iter().map(|clip| clip.bounds).reduce(|bounds, clip| bounds.intersect(clip));
        match (area, clipped) {
            (Some(area), Some(clip)) => Some(area.intersect(clip)),
            (Some(bounds), None) | (None, Some(bounds)) => Some(bounds),
            (None, None) => None,
        }
    }

    /// Paints a shading already rasterized to canvas pixels, clipped to
    /// its area if it has one.
    fn paint_shaded(&mut self, placed: PlacedImage, fill: &FillShading<'_>) {
        if let Some(area) = &fill.area {
            self.push_clip(area);
        }
        // The area's own clip may be waiting too, so this comes after it.
        self.apply_clips(Some(placed_bounds(&placed)));
        // Mesh pixels are device pixels already.
        self.paint_placed(placed, fill.alpha, ImageQuality::Low);
        if fill.area.is_some() {
            self.pop_clip();
        }
    }

    /// Fills an axial shading: its table as a row of pixels laid along the
    /// axis, sampled at the nearest, so that a pixel takes the stop at or
    /// before its offset, measured from the pixel's corner as a scan line
    /// is stepped along. An end that does not extend clips the fill.
    fn fill_axial(&mut self, axial: &Axial, fill: &FillShading<'_>) {
        let table = color_table(fill.shading);
        let (dx, dy) = (f64::from(axial.end.x - axial.start.x), f64::from(axial.end.y - axial.start.y));
        let (Ok(columns), false) = (u16::try_from(table.len()), dx == 0.0 && dy == 0.0) else { return };
        if columns == 0 {
            return;
        }
        let steps = f64::from(columns - 1).max(1.0);
        // Pixel u of the row sits at offset u / steps along the axis.
        let row_to_shading =
            Affine::new([dx / steps, dy / steps, -dy, dx, f64::from(axial.start.x), f64::from(axial.start.y)]);
        let corner = Affine::translate((f64::from(HALF), f64::from(HALF)));
        let shading_to_device = corner * affine(self.to_canvas(fill.transform));
        let canvas = [self.context.width(), self.context.height()];
        let Some(far) = shading_reach(shading_to_device, axial.start, canvas) else { return };
        let row_to_device = shading_to_device * row_to_shading;
        let metadata = PixelMetadata { alpha_type: ImageAlphaType::AlphaPremultiplied, may_have_transparency: false };
        let pixmap = Pixmap::from_parts(table.into_flattened(), columns, 1, metadata);
        let image = Image {
            image: ImageSource::Pixmap(Arc::new(pixmap)),
            sampler: ImageSampler {
                alpha: fill.alpha.clamp(0.0, 1.0),
                quality: ImageQuality::Low,
                x_extend: Extend::Pad,
                y_extend: Extend::Pad,
            },
        };
        let coverage = fill.shading.coverage(far);
        if let Some(coverage) = &coverage {
            self.push_clip(&ClipPath::new(coverage, FillRule::NonZero, fill.transform));
        }
        self.context.set_paint(image);
        if let Some(area) = fill.area {
            let area_to_device = affine(self.to_canvas(area.transform));
            if area_to_device.determinant() != 0.0 {
                let path = bez_path(area.path);
                // A rectangle bounds the fill as it clips: in whole pixels,
                // as MuPDF clips to the area a pattern fills.
                let (path, area_to_device) = match device_rect(&path, area_to_device) {
                    Some(rect) => (pixel_snapped(rect).to_path(PATH_TOLERANCE), Affine::IDENTITY),
                    None => (path, area_to_device),
                };
                self.apply_clips(Some(area_to_device.transform_rect_bbox(path.control_box())));
                self.context.set_transform(area_to_device);
                self.context.set_paint_transform(area_to_device.inverse() * row_to_device);
                self.context.set_fill_rule(fill_rule(area.rule));
                self.context.fill_path(&path);
            }
        } else {
            self.apply_clips(None);
            let (width, height) = (f64::from(self.context.width()), f64::from(self.context.height()));
            self.context.set_transform(Affine::IDENTITY);
            self.context.set_paint_transform(row_to_device);
            self.context.fill_rect(&KurboRect::new(0.0, 0.0, width, height));
        }
        if coverage.is_some() {
            self.pop_clip();
        }
    }

    /// Paints a pixmap where `placed` puts it, at `alpha`, sampled at
    /// `quality`.
    fn paint_placed(&mut self, placed: PlacedImage, alpha: f32, quality: ImageQuality) {
        let (width, height) = (placed.pixmap.width(), placed.pixmap.height());
        let image = Image {
            image: ImageSource::Pixmap(Arc::new(placed.pixmap)),
            sampler: ImageSampler {
                alpha: alpha.clamp(0.0, 1.0),
                quality,
                x_extend: Extend::Pad,
                y_extend: Extend::Pad,
            },
        };
        self.context.set_transform(affine(placed.transform));
        self.context.set_paint_transform(Affine::IDENTITY);
        self.context.set_paint(image);
        self.context.fill_rect(&KurboRect::new(0.0, 0.0, f64::from(width), f64::from(height)));
    }
}

// ========================================================================
// Group Canvases
// ========================================================================

impl Rasterizer {
    /// Starts `group` on a canvas of its own, as large as the one below
    /// but drawn out only over the pixels the group can show in:
    /// transparent if the group is isolated, and otherwise starting as
    /// what lies below it there. False, starting nothing, past the layers'
    /// budget.
    ///
    /// A group that is not isolated but has a blend mode of its own would
    /// need its own alpha, apart from the backdrop it starts from, to blend
    /// with; it is drawn as if isolated instead.
    fn begin_group_canvas(&mut self, group: &Group) -> bool {
        let pixels = self.area_pixels(group.area, self.visible_pixels());
        let keeps_backdrop = !group.isolated && group.blend == BlendMode::Normal;
        let box_bytes = usize::from(pixels.right - pixels.left) * usize::from(pixels.bottom - pixels.top) * RGBA;
        let bytes = if keeps_backdrop { 2 * box_bytes } else { box_bytes };
        if !fits_budget(self.layer_bytes, bytes, self.layer_budget) {
            return false;
        }
        self.layer_bytes += bytes;
        let backdrop = keeps_backdrop.then(|| Arc::new(rasterize_pixels(&mut self.context, pixels)));
        let canvas = RenderContext::new(self.context.width(), self.context.height());
        let outer = std::mem::replace(&mut self.context, canvas);
        if let Some(backdrop) = &backdrop {
            self.paint_pixels(Arc::clone(backdrop), pixels);
        }
        // The clips below still bound what can show, but stay on the canvas
        // below, which the group is copied onto through them; none is
        // popped while the group is open.
        let outer_clips = self.clips.clone();
        for clip in &mut self.clips {
            clip.waiting = false;
        }
        self.groups.push(OpenGroup::Canvas);
        self.group_canvases.push(GroupCanvas {
            alpha: group.alpha.clamp(0.0, 1.0),
            backdrop,
            blend: peniko::BlendMode::from(mix(group.blend)),
            bytes,
            mask: group.mask,
            outer,
            outer_clips,
            outer_layers: std::mem::take(&mut self.context_layers),
            pixels,
        });
        true
    }

    /// Ends the newest group canvas, compositing it onto the one below.
    fn end_group_canvas(&mut self) {
        let Some(canvas) = self.group_canvases.pop() else { return };
        let mut drawn = std::mem::replace(&mut self.context, canvas.outer);
        self.clips = canvas.outer_clips;
        self.context_layers = canvas.outer_layers;
        self.layer_bytes -= canvas.bytes;
        if canvas.pixels.is_empty() {
            return;
        }
        let mut pixels = rasterize_pixels(&mut drawn, canvas.pixels);
        drop(drawn);
        let (width, height) = (self.context.width(), self.context.height());
        let mask = canvas
            .mask
            .and_then(|id| self.masks.get(id.index()))
            .filter(|mask| mask.width() == width && mask.height() == height)
            .cloned();
        self.apply_clips(None);
        let outer_blend = self.context.blend_mode();
        if let Some(backdrop) = canvas.backdrop {
            // The canvas holds the group drawn over its backdrop, which
            // compositing it with Normal leaves where the alpha and mask
            // let less of it show.
            let at = [canvas.pixels.left, canvas.pixels.top];
            mix_toward(&mut pixels, &backdrop, canvas.alpha, mask.as_ref().map(|mask| (mask, at)));
            self.context.set_blend_mode(peniko::BlendMode::new(Mix::Normal, Compose::Copy));
            self.paint_pixels(Arc::new(pixels), canvas.pixels);
        } else {
            self.context.set_blend_mode(peniko::BlendMode::default());
            self.context.push_layer(None, Some(canvas.blend), Some(canvas.alpha), mask, None);
            self.paint_pixels(Arc::new(pixels), canvas.pixels);
            self.context.pop_layer();
        }
        self.context.set_blend_mode(outer_blend);
    }

    /// Paints `pixmap` onto the canvas pixel for pixel, its corner at
    /// `at`'s, as large as `at`.
    fn paint_pixels(&mut self, pixmap: Arc<Pixmap>, at: PixelBox) {
        let (left, top) = (f64::from(at.left), f64::from(at.top));
        let rect = KurboRect::new(left, top, left + f64::from(pixmap.width()), top + f64::from(pixmap.height()));
        let image = Image {
            image: ImageSource::Pixmap(pixmap),
            sampler: ImageSampler {
                alpha: 1.0,
                quality: ImageQuality::Low,
                x_extend: Extend::Pad,
                y_extend: Extend::Pad,
            },
        };
        self.context.set_transform(Affine::IDENTITY);
        self.context.set_paint_transform(Affine::translate((left, top)));
        self.context.set_paint(image);
        self.context.fill_rect(&rect);
    }

    /// The canvas pixels the clips let show.
    fn visible_pixels(&self) -> PixelBox {
        let (width, height) = (self.context.width(), self.context.height());
        let whole = PixelBox { bottom: height, left: 0, right: width, top: 0 };
        self.reach(None).map_or(whole, |reach| PixelBox::covering(reach, whole))
    }

    /// The pixels of `within` that `area`, a box on the interpreter's
    /// canvas, touches; all of them without one.
    fn area_pixels(&self, area: Option<Rectangle>, within: PixelBox) -> PixelBox {
        area.map_or(within, |area| {
            let (x, y) = (f64::from(area.x) - f64::from(self.origin.x), f64::from(area.y) - f64::from(self.origin.y));
            let area = KurboRect::new(x, y, x + f64::from(area.width), y + f64::from(area.height));
            PixelBox::covering(area, within)
        })
    }
}

/// Mixes `drawn`, a group drawn over `backdrop`, back toward the backdrop
/// by what of it `alpha` and the mask hide, the mask's pixel for the
/// first lying at the origin given with it: the backdrop taken out of the
/// group, as a group that is not isolated is, then the group composited
/// onto the backdrop with Normal, come to this. Both are premultiplied.
fn mix_toward(drawn: &mut Pixmap, backdrop: &Pixmap, alpha: f32, mask: Option<(&Mask, [u16; 2])>) {
    let width = usize::from(drawn.width());
    for (index, (pixel, below)) in drawn.data_mut().iter_mut().zip(backdrop.data()).enumerate() {
        let shown = mask.map_or(alpha, |(mask, at)| {
            #[expect(clippy::cast_possible_truncation, reason = "the index of a pixel of a canvas of u16 sides")]
            let (x, y) = ((index % width) as u16, (index / width) as u16);
            alpha * f32::from(mask.sample(at[0] + x, at[1] + y)) / f32::from(u8::MAX)
        });
        let mix = |over: u8, under: u8| {
            let (over, under) = (f32::from(over), f32::from(under));
            unit_to_byte((under + (over - under) * shown) / f32::from(u8::MAX))
        };
        pixel.r = mix(pixel.r, below.r);
        pixel.g = mix(pixel.g, below.g);
        pixel.b = mix(pixel.b, below.b);
        pixel.a = mix(pixel.a, below.a);
    }
}

/// Whether `bytes` more fit under `budget` with the `used` bytes already
/// taken; the first always fits, so a page too large for the budget still
/// draws its first layer or mask.
fn fits_budget(used: usize, bytes: usize, budget: usize) -> bool {
    used == 0 || used + bytes <= budget
}

impl Device for Rasterizer {
    fn fill_path(&mut self, fill: &FillPath<'_>) -> ControlFlow<()> {
        if fill.color.a <= 0.0 {
            return ControlFlow::Continue(());
        }
        let transform = affine(self.to_canvas(fill.transform));
        let path = bez_path(fill.path);
        self.apply_clips(Some(transform.transform_rect_bbox(path.control_box())));
        self.context.set_transform(transform);
        self.context.set_paint(color(fill.color));
        self.context.set_fill_rule(fill_rule(fill.rule));
        self.context.fill_path(&path);
        ControlFlow::Continue(())
    }

    fn stroke_path(&mut self, stroke: &StrokePath<'_>) -> ControlFlow<()> {
        if stroke.color.a <= 0.0 {
            return ControlFlow::Continue(());
        }
        let transform = affine(self.to_canvas(stroke.transform));
        let path = bez_path(stroke.path);
        self.apply_clips(Some(stroke_bounds(stroke.style, transform, &path)));
        // The outline at the tolerance `vello_cpu` strokes at itself.
        let [a, _, _, d, _, _] = transform.as_coeffs();
        let tolerance = VELLO_TOLERANCE / a.abs().max(d.abs()).max(1.0);
        let outline = stroke_outline(&path, &kurbo_stroke(stroke.style, transform, &path), tolerance);
        self.context.set_transform(transform);
        self.context.set_paint(color(stroke.color));
        self.context.set_fill_rule(Fill::NonZero);
        self.context.fill_path(&outline);
        ControlFlow::Continue(())
    }

    fn may_show(&self, area: Rectangle) -> bool {
        // An image's edges may be moved to the pixels around them.
        let area = Rectangle {
            height: area.height + 2.0 * GRID_FIT_REACH,
            width: area.width + 2.0 * GRID_FIT_REACH,
            x: area.x - GRID_FIT_REACH,
            y: area.y - GRID_FIT_REACH,
        };
        !self.area_pixels(Some(area), self.visible_pixels()).is_empty()
    }

    fn supports_masks(&self) -> bool {
        true
    }

    fn begin_mask(&mut self, start: &MaskStart) {
        // Nothing the clips hide shows: a mask lasts only as long as the
        // clips it starts under, which can only narrow meanwhile.
        let visible = self.visible_pixels();
        // Only the group's box needs drawing; the rest is the backdrop.
        let drawn = self.area_pixels(start.area, visible);
        let canvas = RenderContext::new((drawn.right - drawn.left).max(1), (drawn.bottom - drawn.top).max(1));
        let outer = std::mem::replace(&mut self.context, canvas);
        let outer_clips = std::mem::take(&mut self.clips);
        let outer_layers = std::mem::take(&mut self.context_layers);
        let outer_origin = self.origin;
        self.origin = Origin {
            x: outer_origin.x.saturating_add(drawn.left.into()),
            y: outer_origin.y.saturating_add(drawn.top.into()),
        };
        let start = *start;
        self.mask_canvases.push(MaskCanvas { drawn, outer, outer_clips, outer_layers, outer_origin, start, visible });
    }

    fn end_mask(&mut self) -> Option<MaskId> {
        let canvas = self.mask_canvases.pop()?;
        let mut drawn = std::mem::replace(&mut self.context, canvas.outer);
        self.clips = canvas.outer_clips;
        self.context_layers = canvas.outer_layers;
        self.origin = canvas.outer_origin;
        let (background, outside) = match canvas.start.kind {
            MaskKind::Alpha => (TRANSPARENT, 0),
            MaskKind::Luminosity => {
                let backdrop = Rgba { a: 1.0, ..canvas.start.backdrop };
                (backdrop, luminance(color(backdrop).to_rgba8().to_u8_array()))
            }
        };
        let pixmap = rasterize(&mut drawn, background);
        // A mask must cover the whole canvas, but only the visible box is
        // read: the rest stays as zeroed memory, which costs nothing until
        // touched.
        let PixelBox { bottom, left, right, top } = canvas.visible;
        let (width, height) = (self.context.width(), self.context.height());
        let stride = usize::from(width);
        let bytes = stride * usize::from(height);
        if !fits_budget(self.mask_bytes, bytes, self.mask_budget) {
            return None;
        }
        self.mask_bytes += bytes;
        let mut data = vec![0; bytes];
        if outside != 0 {
            for row in data.chunks_exact_mut(stride).take(usize::from(bottom)).skip(usize::from(top)) {
                row[usize::from(left)..usize::from(right)].fill(outside);
            }
        }
        let box_width = usize::from(canvas.drawn.right - canvas.drawn.left);
        let rows = data.chunks_exact_mut(stride).skip(usize::from(canvas.drawn.top));
        for (row, pixels) in rows.zip(pixmap.data().chunks(usize::from(pixmap.width()))) {
            let start = usize::from(canvas.drawn.left);
            for (value, pixel) in row[start..start + box_width].iter_mut().zip(pixels) {
                *value = match canvas.start.kind {
                    MaskKind::Alpha => pixel.a,
                    MaskKind::Luminosity => luminance([pixel.r, pixel.g, pixel.b, pixel.a]),
                };
            }
        }
        self.masks.push(Mask::from_parts(data, width, height));
        self.mask_areas.push(canvas.visible);
        Some(MaskId::new(self.masks.len() - 1))
    }

    fn reuses_mask(&self, id: MaskId) -> bool {
        let visible = self.visible_pixels();
        self.mask_areas.get(id.index()).is_some_and(|area| area.contains(visible))
    }

    fn begin_tile(&mut self, start: &TileStart) -> bool {
        let canvas = RenderContext::new(start.width, start.height);
        let context = std::mem::replace(&mut self.context, canvas);
        let (clips, origin) = (std::mem::take(&mut self.clips), std::mem::take(&mut self.origin));
        let layers = std::mem::take(&mut self.context_layers);
        self.tile_canvases.push(TileCanvas { clips, context, layers, origin });
        true
    }

    fn end_tile(&mut self, fill: &TileFill<'_>) -> ControlFlow<()> {
        let Some(outer) = self.tile_canvases.pop() else { return ControlFlow::Continue(()) };
        let mut drawn = std::mem::replace(&mut self.context, outer.context);
        (self.clips, self.context_layers, self.origin) = (outer.clips, outer.layers, outer.origin);
        let cell = rasterize(&mut drawn, TRANSPARENT);
        let (width, height) = (self.context.width(), self.context.height());
        let whole = PixelBox { bottom: height, left: 0, right: width, top: 0 };
        let target = self.reach(Some(&fill.area)).map_or(whole, |reach| PixelBox::covering(reach, whole));
        if target.left >= target.right || target.top >= target.bottom {
            return ControlFlow::Continue(());
        }
        let layer = paste_tiles(&cell, fill, self.origin, target);
        let at = Transform { e: f32::from(target.left), f: f32::from(target.top), ..Transform::IDENTITY };
        self.push_clip(&fill.area);
        self.apply_clips(Some(KurboRect::new(
            f64::from(target.left),
            f64::from(target.top),
            f64::from(target.right),
            f64::from(target.bottom),
        )));
        // The cell's own objects carry the pattern's alpha.
        self.paint_placed(PlacedImage { pixmap: layer, transform: at }, 1.0, ImageQuality::Low);
        self.pop_clip();
        ControlFlow::Continue(())
    }

    fn push_group(&mut self, group: &Group) {
        let blend = peniko::BlendMode::from(mix(group.blend));
        // One object blended alone matches it composited as a layer, and
        // costs no layer.
        if group.single && group.mask.is_none() && group.alpha >= 1.0 {
            self.groups.push(OpenGroup::Blend(self.context.blend_mode()));
            self.context.set_blend_mode(blend);
            return;
        }
        // Contents that blend must see what they blend with, which only a
        // canvas of their own shows them. The canvas below is drawn out to
        // start it from, so it may hold clips but no layers.
        if group.blends && self.context_layers == 0 && self.begin_group_canvas(group) {
            return;
        }
        // A layer's clips must close inside it, so the waiting ones go
        // first.
        self.apply_clips(None);
        // Page-sized layers stacked by nested groups are the cheapest way
        // from a file to memory, so past the budget a group is blended
        // without one.
        let bytes = usize::from(self.context.width()) * usize::from(self.context.height()) * RGBA;
        if !fits_budget(self.layer_bytes, bytes, self.layer_budget) {
            self.groups.push(OpenGroup::Blend(self.context.blend_mode()));
            self.context.set_blend_mode(blend);
            return;
        }
        let mask = group.mask.and_then(|id| self.masks.get(id.index())).cloned();
        let blend = (group.blend != BlendMode::Normal).then_some(blend);
        let opacity = (group.alpha < 1.0).then_some(group.alpha.max(0.0));
        self.layer_bytes += bytes;
        self.context_layers += 1;
        self.groups.push(OpenGroup::Layer(bytes));
        self.context.push_layer(None, blend, opacity, mask, None);
    }

    fn pop_group(&mut self) {
        match self.groups.pop() {
            Some(OpenGroup::Blend(outer)) => self.context.set_blend_mode(outer),
            Some(OpenGroup::Canvas) => self.end_group_canvas(),
            Some(OpenGroup::Layer(bytes)) => {
                self.layer_bytes -= bytes;
                self.context_layers -= 1;
                self.context.pop_layer();
            }
            None => {}
        }
    }

    fn fill_shading(&mut self, fill: &FillShading<'_>) -> ControlFlow<()> {
        if fill.alpha <= 0.0 {
            return ControlFlow::Continue(());
        }
        let (width, height) = (self.context.width(), self.context.height());
        let to_canvas = self.to_canvas(fill.transform);
        let reach = self.reach(fill.area.as_ref());
        let placed = match &fill.shading.geometry {
            ShadingGeometry::Mesh(triangles) => {
                rasterize_mesh(triangles, |[r, g, b]| [r, g, b].map(unit_to_byte), to_canvas, reach, [width, height])
            }
            ShadingGeometry::OffsetMesh(triangles) => {
                let table = color_table(fill.shading);
                if table.is_empty() {
                    return ControlFlow::Continue(());
                }
                let shade = |[offset]: [f32; 1]| {
                    let [r, g, b, _] = table[table_index(offset, table.len())];
                    [r, g, b]
                };
                rasterize_mesh(triangles, shade, to_canvas, reach, [width, height])
            }
            ShadingGeometry::Axial(axial) => {
                self.fill_axial(axial, fill);
                return ControlFlow::Continue(());
            }
            ShadingGeometry::Radial(radial) => {
                rasterize_radial(radial, fill.shading, to_canvas, reach, [width, height])
            }
        };
        if let Some(placed) = placed {
            self.paint_shaded(placed, fill);
        }
        ControlFlow::Continue(())
    }

    fn draw_image(&mut self, draw: &DrawImage<'_>) -> ControlFlow<()> {
        // Fitted where the interpreter places it, so a part of a page drawn
        // on a canvas of its own rounds as the whole does.
        let fitted = draw
            .grid_fit
            .then(|| grid_fit(draw.placement, draw.image.width, draw.image.height, draw.one_row_a_pixel))
            .flatten();
        let transform = self.to_canvas(fitted.unwrap_or(draw.transform));
        let Some(placed) = place_image(draw.image, transform) else { return ControlFlow::Continue(()) };
        self.apply_clips(Some(placed_bounds(&placed)));
        let sides = [placed.pixmap.width(), placed.pixmap.height()];
        let quality = image_quality(placed.transform, sides, draw.image.interpolate);
        self.paint_placed(placed, draw.alpha, quality);
        ControlFlow::Continue(())
    }

    fn push_clip(&mut self, clip: &ClipPath<'_>) {
        let transform = affine(self.to_canvas(clip.transform));
        let path = bez_path(clip.path);
        if let Some(rect) = device_rect(&path, transform) {
            self.clips.push(Clip { bounds: rect, waiting: true });
            return;
        }
        self.apply_clips(None);
        self.context.set_transform(transform);
        self.context.set_fill_rule(fill_rule(clip.rule));
        self.context.push_clip_path(&path);
        self.clips.push(Clip { bounds: transform.transform_rect_bbox(path.control_box()), waiting: false });
    }

    fn push_stroke_clip(&mut self, stroke: &StrokePath<'_>) {
        let transform = affine(self.to_canvas(stroke.transform));
        let path = bez_path(stroke.path);
        let style = kurbo_stroke(stroke.style, transform, &path);
        // The outline is in user space; keep its error under the device's.
        let [a, b, c, d, _, _] = transform.as_coeffs();
        let scale = (a * d - b * c).abs().sqrt();
        let tolerance = if scale > 0.0 { STROKE_TOLERANCE / scale } else { STROKE_TOLERANCE };
        let outline = stroke_outline(&path, &style, tolerance);
        self.apply_clips(None);
        self.context.set_transform(transform);
        self.context.set_fill_rule(Fill::NonZero);
        self.context.push_clip_path(&outline);
        self.clips.push(Clip { bounds: transform.transform_rect_bbox(outline.control_box()), waiting: false });
    }

    fn pop_clip(&mut self) {
        if self.clips.pop().is_some_and(|clip| !clip.waiting) {
            self.context.pop_clip();
        }
    }
}

// ========================================================================
// Origin
// ========================================================================

impl Origin {
    #[expect(clippy::cast_precision_loss, reason = "a page drawn past f32's whole numbers has no pixels to miss")]
    fn to_f32(self) -> [f32; 2] {
        [self.x as f32, self.y as f32]
    }
}

// ========================================================================
// PixelBox
// ========================================================================

impl PixelBox {
    /// Whether every pixel of `other` lies in this box; an empty box lies
    /// in any.
    fn contains(self, other: Self) -> bool {
        other.is_empty()
            || (self.left <= other.left
                && self.top <= other.top
                && other.right <= self.right
                && other.bottom <= self.bottom)
    }

    /// Whether the box holds no pixel.
    fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    /// The pixels `rect` touches, cut to `within`.
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to the box")]
    fn covering(rect: KurboRect, within: Self) -> Self {
        let clamp = |value: f64, low: u16, high: u16| value.clamp(f64::from(low), f64::from(high)) as u16;
        let (left, top) =
            (clamp(rect.x0.floor(), within.left, within.right), clamp(rect.y0.floor(), within.top, within.bottom));
        let right = clamp(rect.x1.ceil(), within.left, within.right).max(left);
        let bottom = clamp(rect.y1.ceil(), within.top, within.bottom).max(top);
        Self { bottom, left, right, top }
    }
}

// ========================================================================
// Images
// ========================================================================

/// An image as the rasterizer samples it.
struct PlacedImage {
    pixmap: Pixmap,
    /// From the pixmap's pixels to device space.
    transform: Transform,
}

/// How to sample an image of `sides` pixels placed by `transform`:
/// bilinear when it is rotated or skewed, or enlarged by up
/// to twice or by any amount if it asks to `interpolate`; nearest
/// otherwise, so a large enlargement keeps hard pixel edges. An image
/// counts as enlarged when it covers more device pixels than it has, by
/// as little as one.
fn image_quality(transform: Transform, sides: [u16; 2], interpolate: bool) -> ImageQuality {
    let skewed = transform.b.abs() > GRID_FIT_EPSILON || transform.c.abs() > GRID_FIT_EPSILON;
    let (scale_x, scale_y) = (transform.a.hypot(transform.b), transform.c.hypot(transform.d));
    let [width, height] = sides.map(f32::from);
    let enlarged = scale_x * width > width + GRID_FIT_EPSILON || scale_y * height > height + GRID_FIT_EPSILON;
    let far = scale_x > MAX_SMOOTH_ENLARGEMENT || scale_y > MAX_SMOOTH_ENLARGEMENT;
    if (skewed || enlarged) && (interpolate || !far) { ImageQuality::Medium } else { ImageQuality::Low }
}

/// An upright image's pixels placed by `placement`, the unit square's
/// transform, with its edges grown to whole device pixels ([`fit_axis`]). Without this, an image
/// drawn at nearly its own size drops a row or column where nearest
/// sampling slips. `None` for a rotated or skewed image, which is left as
/// it is.
fn grid_fit(placement: Transform, width: u32, height: u32, one_row_a_pixel: bool) -> Option<Transform> {
    if placement.b.abs() > GRID_FIT_EPSILON || placement.c.abs() > GRID_FIT_EPSILON {
        return None;
    }
    #[expect(clippy::cast_precision_loss, reason = "image sides fit f32 exactly well past any limit")]
    let (columns, rows) = (width as f32, height as f32);
    let (e, a) = fit_axis(placement.e, placement.a);
    // MuPDF paints an image drawn row for row with the matrix it is given,
    // fitted from its last row's edge; one it scales, it scales from its
    // first row, whose edge f32 finds by adding the height.
    let (f, d) = if one_row_a_pixel {
        fit_axis(placement.f, placement.d)
    } else {
        let (top, span) = fit_axis(placement.f + placement.d, -placement.d);
        (top + span, -span)
    };
    let fitted = Transform { a, b: placement.b, c: placement.c, d, e, f };
    // Pixel (x, y) lies at (x / width, 1 - y / height) in the unit square.
    let to_unit = Transform { a: columns.recip(), b: 0.0, c: 0.0, d: -rows.recip(), e: 0.0, f: 1.0 };
    Some(to_unit.then(fitted))
}

/// One axis of an image fitted to whole pixels: from `origin`, one of its
/// edges, across `extent`, the image's whole side, signed. The origin moves
/// out to the pixel boundary at or past it, as the truncation of a float
/// finds it, and the far edge out to the next boundary unless it lies
/// within [`GRID_FIT_FAR_EDGE_EPSILON`] of one: an origin a rounding error
/// inside a boundary widens the image by a pixel.
fn fit_axis(origin: f32, extent: f32) -> (f32, f32) {
    if extent == 0.0 {
        return (origin, extent);
    }
    let forward = extent > 0.0;
    let mut start = origin.trunc();
    if forward && start - origin > GRID_FIT_FAR_EDGE_EPSILON {
        start -= 1.0;
    } else if !forward && origin - start > GRID_FIT_FAR_EDGE_EPSILON {
        start += 1.0;
    }
    let widened = extent + (origin - start);
    let mut fitted = widened.trunc();
    if forward && widened - fitted > GRID_FIT_FAR_EDGE_EPSILON {
        fitted += 1.0;
    } else if !forward && fitted - widened > GRID_FIT_FAR_EDGE_EPSILON {
        fitted -= 1.0;
    }
    (start, fitted)
}

/// The image as a pixmap no larger than it covers on the page, averaged
/// down when it shrinks, so sampling it does not alias.
fn place_image(image: &RgbaImage, transform: Transform) -> Option<PlacedImage> {
    let side = |pixels: u32| u16::try_from(pixels).ok().filter(|&pixels| pixels > 0);
    let (width, height) = (side(image.width)?, side(image.height)?);
    let footprint = |x: f32, y: f32, pixels: u16| {
        // Rounding error must not add a pixel to a grid-fitted side.
        let covered = (x.hypot(y) * f32::from(pixels) - GRID_FIT_EPSILON).ceil().max(1.0);
        // Never larger than the source; a NaN falls back to it.
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 1..=pixels")]
        let target = covered.min(f32::from(pixels)) as u16;
        if target == 0 { pixels } else { target }
    };
    let target_width = footprint(transform.a, transform.b, width);
    let target_height = footprint(transform.c, transform.d, height);
    if (target_width, target_height) == (width, height) {
        let metadata = PixelMetadata { alpha_type: ImageAlphaType::Alpha, may_have_transparency: image.has_alpha };
        let pixmap = Pixmap::from_parts(image.data.clone(), width, height, metadata);
        return Some(PlacedImage { pixmap, transform });
    }
    let data = downscale(image, u32::from(target_width), u32::from(target_height));
    let metadata =
        PixelMetadata { alpha_type: ImageAlphaType::AlphaPremultiplied, may_have_transparency: image.has_alpha };
    let pixmap = Pixmap::from_parts(data, target_width, target_height, metadata);
    let scale_x = f32::from(width) / f32::from(target_width);
    let scale_y = f32::from(height) / f32::from(target_height);
    let scale = Transform { a: scale_x, b: 0.0, c: 0.0, d: scale_y, e: 0.0, f: 0.0 };
    Some(PlacedImage { pixmap, transform: scale.then(transform) })
}

/// Averages each target pixel over the area of the source it covers, and
/// returns premultiplied RGBA. Colors are weighted by alpha, unless the
/// alpha is a separate mask's, which averages apart: see
/// [`RgbaImage::mask_alpha`]. Source rows are summed a target column at a
/// time; an image with unweighted colors skips the multiply.
fn downscale(image: &RgbaImage, width: u32, height: u32) -> Vec<u8> {
    let columns = AxisWeights::filtered(image.width, width);
    let rows = AxisWeights::filtered(image.height, height);
    let count = columns.total * rows.total;
    let row_len = image.width as usize * RGBA;
    let mut sums = vec![[0_u64; RGBA]; width as usize];
    let mut out = Vec::with_capacity(width as usize * height as usize * RGBA);
    let weighted = image.has_alpha && !image.mask_alpha;
    for span in &rows.spans {
        let source_rows = image.data[span.first * row_len..].chunks_exact(row_len);
        for (row, &row_weight) in source_rows.zip(&rows.weights[span.weights.clone()]) {
            let pixels = row.as_chunks::<RGBA>().0;
            if weighted {
                add_row::<true>(&mut sums, &columns, pixels, row_weight);
            } else {
                add_row::<false>(&mut sums, &columns, pixels, row_weight);
            }
        }
        for sum in &mut sums {
            #[expect(clippy::cast_possible_truncation, reason = "an average of bytes")]
            let average = |value: u64, divisor: u64| ((value + divisor / 2) / divisor) as u8;
            let alpha = average(sum[3], count);
            // Weighted colors sum premultiplied already; plain averages
            // are premultiplied by the averaged alpha.
            let color = |value: u64| {
                if weighted {
                    average(value, count * u64::from(u8::MAX))
                } else {
                    average(u64::from(average(value, count)) * u64::from(alpha), u64::from(u8::MAX))
                }
            };
            out.extend_from_slice(&[color(sum[0]), color(sum[1]), color(sum[2]), alpha]);
            *sum = [0; RGBA];
        }
    }
    out
}

/// Adds a source row's pixels, by `row_weight` and each one's share of
/// the target columns, to the columns' sums: colors weighted by alpha when
/// `WEIGHTED`, a constant so that the unweighted case loses the multiply.
fn add_row<const WEIGHTED: bool>(
    sums: &mut [[u64; RGBA]],
    columns: &AxisWeights,
    pixels: &[[u8; RGBA]],
    row_weight: u32,
) {
    for (sum, span) in sums.iter_mut().zip(&columns.spans) {
        let weights = &columns.weights[span.weights.clone()];
        let Some(covered) = pixels.get(span.first..span.first + weights.len()) else { continue };
        let mut part = [0_u64; RGBA];
        for (&[r, g, b, a], &weight) in covered.iter().zip(weights) {
            let weight = u64::from(weight);
            let color_weight = if WEIGHTED { weight * u64::from(a) } else { weight };
            part[0] += u64::from(r) * color_weight;
            part[1] += u64::from(g) * color_weight;
            part[2] += u64::from(b) * color_weight;
            part[3] += u64::from(a) * weight;
        }
        for (total, part) in sum.iter_mut().zip(part) {
            *total += part * u64::from(row_weight);
        }
    }
}

// ========================================================================
// Tiles
// ========================================================================

/// A pixmap covering `target`, of canvas pixels, with `cell` pasted at
/// every copy of `fill`'s grid, each over the ones before:
/// a copy's device offset is truncated to whole pixels, so the copies
/// share the cell's antialiasing. `origin` is the canvas's place on the
/// device.
fn paste_tiles(cell: &Pixmap, fill: &TileFill<'_>, origin: Origin, target: PixelBox) -> Pixmap {
    let (width, height) = (target.right - target.left, target.bottom - target.top);
    let mut layer = Pixmap::new(width, height);
    let (cell_width, cell_height) = (i64::from(cell.width()), i64::from(cell.height()));
    let (width, height) = (i64::from(width), i64::from(height));
    let source = cell.data_as_u8_slice();
    let destination = layer.data_as_u8_slice_mut();
    let shift = [i64::from(origin.x) + i64::from(target.left), i64::from(origin.y) + i64::from(target.top)];
    let [across, down] = fill.steps;
    for row in fill.grid.rows[0]..=fill.grid.rows[1] {
        for column in fill.grid.columns[0]..=fill.grid.columns[1] {
            #[expect(clippy::cast_precision_loss, reason = "tile indexes are small")]
            let (column, row) = (column as f32, row as f32);
            let x = fill.origin.x + column * across.x + row * down.x;
            let y = fill.origin.y + column * across.y + row * down.y;
            // Truncated toward zero, as C converts a float to an integer.
            #[expect(clippy::cast_possible_truncation, reason = "tiles go at truncated offsets")]
            let (x, y) = (x as i64 - shift[0], y as i64 - shift[1]);
            let (left, right) = (x.max(0), (x + cell_width).min(width));
            let (top, bottom) = (y.max(0), (y + cell_height).min(height));
            if left >= right || top >= bottom {
                continue;
            }
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "within both pixmaps")]
            for line in top..bottom {
                let from = (((line - y) * cell_width + left - x) as usize) * RGBA;
                let to = ((line * width + left) as usize) * RGBA;
                let span = ((right - left) as usize) * RGBA;
                paint_over(&source[from..from + span], &mut destination[to..to + span]);
            }
        }
    }
    layer
}

/// Composites premultiplied `source` pixels over `destination`, in
/// integer steps with a shift for the division.
fn paint_over(source: &[u8], destination: &mut [u8]) {
    let pixels = source.as_chunks::<RGBA>().0.iter().zip(destination.as_chunks_mut::<RGBA>().0);
    for (source, destination) in pixels {
        match source[3] {
            0 => {}
            u8::MAX => *destination = *source,
            alpha => {
                // Alpha widens to 0..=256, and the destination keeps the rest
                // with a shift.
                let keep = 256 - (u32::from(alpha) + (u32::from(alpha) >> 7));
                for (channel, &paint) in destination.iter_mut().zip(source) {
                    #[expect(clippy::cast_possible_truncation, reason = "a byte scaled below 1")]
                    let kept = ((u32::from(*channel) * keep) >> 8) as u8;
                    *channel = paint.saturating_add(kept);
                }
            }
        }
    }
}

// ========================================================================
// Conversion
// ========================================================================

fn affine(transform: Transform) -> Affine {
    let Transform { a, b, c, d, e, f } = transform;
    Affine::new([a, b, c, d, e, f].map(f64::from))
}

impl MeshCorner<3> for MeshVertex {
    fn point(&self) -> Point {
        self.point
    }

    fn values(&self) -> [f32; 3] {
        [self.color.r, self.color.g, self.color.b]
    }
}

impl MeshCorner<1> for OffsetVertex {
    fn point(&self) -> Point {
        self.point
    }

    fn values(&self) -> [f32; 1] {
        [self.offset]
    }
}

/// Fills mesh triangles, placed by `transform`, into a pixmap over the
/// part of a `width` by `height` canvas they cover and `reach` allows,
/// each pixel colored by `shade` of its triangle's corner values blended
/// at its center. Pixels outside every triangle stay transparent.
fn rasterize_mesh<const N: usize>(
    triangles: &[[impl MeshCorner<N>; 3]],
    shade: impl Fn([f32; N]) -> [u8; 3],
    transform: Transform,
    reach: Option<KurboRect>,
    [width, height]: [u16; 2],
) -> Option<PlacedImage> {
    let corners: Vec<[Point; 3]> =
        triangles.iter().map(|triangle| triangle.each_ref().map(|corner| transform.apply(corner.point()))).collect();
    let (mut low, mut high) =
        (Point { x: f32::INFINITY, y: f32::INFINITY }, Point { x: f32::NEG_INFINITY, y: f32::NEG_INFINITY });
    for point in corners.iter().flatten().filter(|point| point.x.is_finite() && point.y.is_finite()) {
        (low.x, low.y, high.x, high.y) =
            (low.x.min(point.x), low.y.min(point.y), high.x.max(point.x), high.y.max(point.y));
    }
    // Only what the clips and area let show is painted.
    if let Some(reach) = reach {
        #[expect(clippy::cast_possible_truncation, reason = "canvas coordinates are f32")]
        let (x0, y0, x1, y1) = (reach.x0 as f32, reach.y0 as f32, reach.x1 as f32, reach.y1 as f32);
        (low.x, low.y, high.x, high.y) = (low.x.max(x0), low.y.max(y0), high.x.min(x1), high.y.min(y1));
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to the canvas")]
    let clamp = |value: f32, side: u16| value.clamp(0.0, f32::from(side)) as u16;
    let (left, top) = (clamp(low.x.floor(), width), clamp(low.y.floor(), height));
    let (right, bottom) = (clamp(high.x.ceil(), width), clamp(high.y.ceil(), height));
    if right <= left || bottom <= top {
        return None;
    }
    let (columns, rows) = (right - left, bottom - top);
    let mut data = vec![0_u8; usize::from(columns) * usize::from(rows) * RGBA];
    for (triangle, points) in triangles.iter().zip(&corners) {
        let values = triangle.each_ref().map(MeshCorner::values);
        paint_triangle(points, values, &shade, [left, top, right, bottom], &mut data);
    }
    // Every pixel is opaque or clear, so it is premultiplied either way.
    let metadata = PixelMetadata { alpha_type: ImageAlphaType::AlphaPremultiplied, may_have_transparency: true };
    let pixmap = Pixmap::from_parts(data, columns, rows, metadata);
    let place = Transform { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: f32::from(left), f: f32::from(top) };
    Some(PlacedImage { pixmap, transform: place })
}

/// Paints one mesh triangle, at canvas points `[a, b, c]`, into `data`,
/// the RGBA pixels of the canvas box `[left, top, right, bottom]`: each
/// pixel whose center the triangle holds gets `shade` of its corners'
/// `values` blended by the center's barycentric weights.
fn paint_triangle<const N: usize>(
    &[a, b, c]: &[Point; 3],
    values: [[f32; N]; 3],
    shade: &impl Fn([f32; N]) -> [u8; 3],
    [left, top, right, bottom]: [u16; 4],
    data: &mut [u8],
) {
    // An edge function's value at (x, y) is step_x * x + step_y * y + base.
    let edge = |from: Point, to: Point| {
        let (step_x, step_y) = (-(to.y - from.y), to.x - from.x);
        [step_x, step_y, -(step_x * from.x + step_y * from.y)]
    };
    let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    if area == 0.0 || !area.is_finite() {
        return;
    }
    // The weights of a and b, as linear functions of the pixel center.
    let [weight_a, weight_b] = [edge(b, c), edge(c, a)].map(|line| line.map(|term| term / area));
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to the box")]
    let span = |from: f32, to: f32, start: u16, end: u16| {
        let (start, end) = (f32::from(start), f32::from(end));
        (from.floor().clamp(start, end) as u16, to.ceil().clamp(start, end) as u16)
    };
    let (x0, x1) = span(a.x.min(b.x).min(c.x), a.x.max(b.x).max(c.x), left, right);
    let (y0, y1) = span(a.y.min(b.y).min(c.y), a.y.max(b.y).max(c.y), top, bottom);
    let columns = usize::from(right - left);
    let start_x = f32::from(x0) + HALF;
    for y in y0..y1 {
        let center_y = f32::from(y) + HALF;
        let mut first = weight_a[0] * start_x + weight_a[1] * center_y + weight_a[2];
        let mut second = weight_b[0] * start_x + weight_b[1] * center_y + weight_b[2];
        let row = usize::from(y - top) * columns;
        for x in x0..x1 {
            let third = 1.0 - first - second;
            if first >= -MESH_EDGE_SLACK && second >= -MESH_EDGE_SLACK && third >= -MESH_EDGE_SLACK {
                let blend = std::array::from_fn(|index| {
                    values[0][index] * first + values[1][index] * second + values[2][index] * third
                });
                let [red, green, blue] = shade(blend);
                let pixel = (row + usize::from(x - left)) * RGBA;
                data[pixel..pixel + RGBA].copy_from_slice(&[red, green, blue, u8::MAX]);
            }
            first += weight_a[0];
            second += weight_b[0];
        }
    }
}

/// A value in 0..=1 as the nearest byte, without the slow `round` call.
fn unit_to_byte(value: f32) -> u8 {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to a byte")]
    let byte = (value.clamp(0.0, 1.0) * f32::from(u8::MAX) + HALF) as u8;
    byte
}

/// The canvas pixels, left, top, right and bottom, inside `reach`, or
/// `None` if there are none.
fn canvas_span(reach: Option<KurboRect>, [width, height]: [u16; 2]) -> Option<(u16, u16, u16, u16)> {
    let whole = KurboRect::new(0.0, 0.0, f64::from(width), f64::from(height));
    let bounds = reach.map_or(whole, |reach| reach.intersect(whole));
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "within the canvas")]
    let span = (bounds.x0.floor() as u16, bounds.y0.floor() as u16, bounds.x1.ceil() as u16, bounds.y1.ceil() as u16);
    (span.2 > span.0 && span.3 > span.1).then_some(span)
}

/// A radial shading over the canvas pixels inside `reach` (all of them
/// when `None`), through `transform` from shading space. Each pixel takes
/// the color of the circle with the largest `t` that covers it, as the PDF
/// specification paints them: `t` runs from 0 to 1, and past an end only
/// where that end extends, while the radius is not negative.
/// How far from `start`, in shading space, the canvas reaches through
/// `shading_to_device`: the distance to its farthest corner. `None` where
/// the transform squashes the shading flat, so it draws nothing.
fn shading_reach(shading_to_device: Affine, start: Point, [width, height]: [u16; 2]) -> Option<f32> {
    if shading_to_device.determinant() == 0.0 {
        return None;
    }
    let to_shading = shading_to_device.inverse();
    let start = kurbo_point(start);
    let (width, height) = (f64::from(width), f64::from(height));
    let far = [(0.0, 0.0), (width, 0.0), (0.0, height), (width, height)]
        .into_iter()
        .map(|(x, y)| (to_shading * kurbo::Point::new(x, y)).distance(start))
        .fold(0.0, f64::max);
    #[expect(clippy::cast_possible_truncation, reason = "geometry is f32")]
    Some(far as f32)
}

fn rasterize_radial(
    radial: &Radial,
    shading: &Shading,
    transform: Transform,
    reach: Option<KurboRect>,
    [width, height]: [u16; 2],
) -> Option<PlacedImage> {
    let to_shading = transform.inverse()?;
    let (left, top, right, bottom) = canvas_span(reach, [width, height])?;
    let colors = color_table(shading);
    if colors.is_empty() {
        return None;
    }
    let (columns, rows) = (right - left, bottom - top);
    let mut data = vec![0_u8; usize::from(columns) * usize::from(rows) * RGBA];
    let (start, end) = (radial.start, radial.end);
    let (dx, dy, dr) = (end.x - start.x, end.y - start.y, radial.end_radius - radial.start_radius);
    let a = dx * dx + dy * dy - dr * dr;
    // An extended end reaches as far as [`RADIAL_EXTENT`] lets it.
    let [low, high] = [
        if shading.extend[0] { -RADIAL_EXTENT } else { 0.0 },
        if shading.extend[1] { 1.0 + RADIAL_EXTENT } else { 1.0 },
    ];
    // The radius stays non-negative below or above where it reaches 0.
    let zero = -radial.start_radius / dr;
    let highest = if dr < 0.0 { high.min(zero) } else { high };
    let lowest = if dr > 0.0 { low.max(zero) } else { low };
    for (row, y) in (top..bottom).enumerate() {
        for (column, x) in (left..right).enumerate() {
            let at = to_shading.apply(Point { x: f32::from(x) + 0.5, y: f32::from(y) + 0.5 });
            let (px, py) = (at.x - start.x, at.y - start.y);
            // Circle t passes through the point where a t² - 2 b t + c = 0.
            let b = px * dx + py * dy + radial.start_radius * dr;
            let c = px * px + py * py - radial.start_radius * radial.start_radius;
            let Some(t) = last_circle_through(a, b, c, lowest, highest) else { continue };
            let pixel = (row * usize::from(columns) + column) * RGBA;
            data[pixel..pixel + RGBA].copy_from_slice(&colors[table_index(t, colors.len())]);
        }
    }
    // Every pixel is opaque or clear, so it is premultiplied either way.
    let metadata = PixelMetadata { alpha_type: ImageAlphaType::AlphaPremultiplied, may_have_transparency: true };
    let pixmap = Pixmap::from_parts(data, columns, rows, metadata);
    let place = Transform { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: f32::from(left), f: f32::from(top) };
    Some(PlacedImage { pixmap, transform: place })
}

/// The largest `t` from `lowest` to `highest` where `a t² - 2 b t + c`
/// is 0: the last circle of a radial shading whose outline passes
/// through a point, as the circles are swept from `t` = 0 to 1.
fn last_circle_through(a: f32, b: f32, c: f32, lowest: f32, highest: f32) -> Option<f32> {
    let roots = if a.abs() < f32::EPSILON {
        [c / (2.0 * b), f32::NAN]
    } else {
        let discriminant = b * b - a * c;
        if discriminant < 0.0 {
            return None;
        }
        let root = discriminant.sqrt();
        [(b + root) / a, (b - root) / a]
    };
    roots.into_iter().filter(|&t| t.is_finite() && t >= lowest && t <= highest).reduce(f32::max)
}

/// A shading's stops as opaque bytes, the table a pixel's color is
/// looked up in: see [`table_index`].
fn color_table(shading: &Shading) -> Vec<[u8; RGBA]> {
    shading
        .stops
        .iter()
        .map(|stop| {
            let [r, g, b] = [stop.color.r, stop.color.g, stop.color.b].map(unit_to_byte);
            [r, g, b, u8::MAX]
        })
        .collect()
}

/// Where offset `t` falls in a table of `len` evenly spaced stops: the
/// stop at or before it, as a shaded pixel's color is looked up by its
/// offset in 255ths rounded down.
fn table_index(t: f32, len: usize) -> usize {
    #[expect(clippy::cast_precision_loss, reason = "a few hundred stops")]
    let top = len.saturating_sub(1) as f32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to the table")]
    let index = (t.clamp(0.0, 1.0) * top) as usize;
    index.min(len.saturating_sub(1))
}

/// Rasterizes everything drawn into `context` over `background`.
fn rasterize(context: &mut RenderContext, background: Rgba) -> Pixmap {
    context.flush();
    let mut pixmap = Pixmap::new(context.width(), context.height());
    let settings = RasterizerSettings { target_init: TargetInit::Clear(color(background)), ..Default::default() };
    context.render_with(&mut pixmap, &mut Resources::default(), settings);
    pixmap
}

/// Rasterizes the `pixels` of `context`'s canvas, over transparent.
fn rasterize_pixels(context: &mut RenderContext, pixels: PixelBox) -> Pixmap {
    context.flush();
    let mut pixmap = Pixmap::new((pixels.right - pixels.left).max(1), (pixels.bottom - pixels.top).max(1));
    let settings =
        RasterizerSettings { offset: (-i32::from(pixels.left), -i32::from(pixels.top)), ..Default::default() };
    context.render_with(&mut pixmap, &mut Resources::default(), settings);
    pixmap
}

/// `rect` grown to the whole pixels it touches, as a rectangle clips: by
/// a scissor box, not an anti-aliased mask. An edge within
/// [`RECT_EPSILON`] of a pixel boundary stays on it.
fn pixel_snapped(rect: KurboRect) -> KurboRect {
    KurboRect::new(
        (rect.x0 + RECT_EPSILON).floor(),
        (rect.y0 + RECT_EPSILON).floor(),
        (rect.x1 - RECT_EPSILON).ceil(),
        (rect.y1 - RECT_EPSILON).ceil(),
    )
}

/// The device rectangle `path` outlines through `transform`, if it is one
/// rectangle with sides along the axes.
fn device_rect(path: &BezPath, transform: Affine) -> Option<KurboRect> {
    let mut corners = Vec::with_capacity(RECT_CORNERS + 1);
    for element in path.elements() {
        match *element {
            kurbo::PathEl::MoveTo(point) if corners.is_empty() => corners.push(transform * point),
            kurbo::PathEl::LineTo(point) => corners.push(transform * point),
            kurbo::PathEl::ClosePath => {}
            kurbo::PathEl::MoveTo(_) | kurbo::PathEl::QuadTo(..) | kurbo::PathEl::CurveTo(..) => return None,
        }
    }
    // A closing line back to the start adds nothing.
    if corners.len() == RECT_CORNERS + 1 && corners.first() == corners.last() {
        corners.pop();
    }
    if corners.len() != RECT_CORNERS {
        return None;
    }
    let rect = KurboRect::from_points(corners[0], corners[2]);
    let on_corner = |point: &kurbo::Point| {
        let near = |value: f64, edge: f64| (value - edge).abs() <= RECT_EPSILON;
        (near(point.x, rect.x0) || near(point.x, rect.x1)) && (near(point.y, rect.y0) || near(point.y, rect.y1))
    };
    // Each side runs along one axis: neighbors share an x or a y.
    let along_axes = (0..RECT_CORNERS).all(|at| {
        let (from, to) = (corners[at], corners[(at + 1) % RECT_CORNERS]);
        (from.x - to.x).abs() <= RECT_EPSILON || (from.y - to.y).abs() <= RECT_EPSILON
    });
    (corners.iter().all(on_corner) && along_axes && rect.is_finite()).then_some(rect)
}

/// The canvas box a placed pixmap covers.
fn placed_bounds(placed: &PlacedImage) -> KurboRect {
    let (width, height) = (f64::from(placed.pixmap.width()), f64::from(placed.pixmap.height()));
    affine(placed.transform).transform_rect_bbox(KurboRect::new(0.0, 0.0, width, height))
}

/// A canvas box that holds the stroke of `path` through `transform`:
/// its control box widened by the farthest a join or cap reaches.
fn stroke_bounds(style: &StrokeStyle, transform: Affine, path: &BezPath) -> KurboRect {
    let [a, b, c, d, _, _] = transform.as_coeffs();
    // No direction stretches more than the matrix's Frobenius norm.
    let stretch = (a * a + b * b + c * c + d * d).sqrt();
    let reach = f64::from(style.width.abs()) / 2.0 * f64::from(style.miter_limit).max(std::f64::consts::SQRT_2);
    // A hairline is under a pixel wide whatever its width.
    let pad = reach * stretch + 1.0;
    let bounds = transform.transform_rect_bbox(path.control_box());
    KurboRect::new(bounds.x0 - pad, bounds.y0 - pad, bounds.x1 + pad, bounds.y1 + pad)
}

/// A premultiplied pixel's luminance as a mask value, as `vello_cpu`
/// computes it.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a weighted mean of bytes")]
fn luminance([r, g, b, _]: [u8; 4]) -> u8 {
    let unit = |value: u8| f32::from(value) / f32::from(u8::MAX);
    let luma = unit(r) * LUMA_RED + unit(g) * LUMA_GREEN + unit(b) * LUMA_BLUE;
    (luma * f32::from(u8::MAX) + 0.5) as u8
}

fn mix(blend: BlendMode) -> Mix {
    match blend {
        BlendMode::Color => Mix::Color,
        BlendMode::ColorBurn => Mix::ColorBurn,
        BlendMode::ColorDodge => Mix::ColorDodge,
        BlendMode::Darken => Mix::Darken,
        BlendMode::Difference => Mix::Difference,
        BlendMode::Exclusion => Mix::Exclusion,
        BlendMode::HardLight => Mix::HardLight,
        BlendMode::Hue => Mix::Hue,
        BlendMode::Lighten => Mix::Lighten,
        BlendMode::Luminosity => Mix::Luminosity,
        BlendMode::Multiply => Mix::Multiply,
        BlendMode::Normal => Mix::Normal,
        BlendMode::Overlay => Mix::Overlay,
        BlendMode::Saturation => Mix::Saturation,
        BlendMode::Screen => Mix::Screen,
        BlendMode::SoftLight => Mix::SoftLight,
    }
}

fn color(color: Rgba) -> AlphaColor<Srgb> {
    AlphaColor::new([color.r, color.g, color.b, color.a])
}

fn fill_rule(rule: FillRule) -> Fill {
    match rule {
        FillRule::EvenOdd => Fill::EvenOdd,
        FillRule::NonZero => Fill::NonZero,
    }
}

fn kurbo_point(point: Point) -> kurbo::Point {
    kurbo::Point::new(f64::from(point.x), f64::from(point.y))
}

fn bez_path(path: &Path) -> BezPath {
    let mut out = BezPath::new();
    for element in path.elements() {
        match *element {
            PathElement::Close => out.close_path(),
            PathElement::CurveTo(curve) => {
                out.curve_to(kurbo_point(curve.control1), kurbo_point(curve.control2), kurbo_point(curve.end));
            }
            PathElement::LineTo(point) => out.line_to(kurbo_point(point)),
            PathElement::MoveTo(point) => out.move_to(kurbo_point(point)),
        }
    }
    out
}

/// The stroke for `style` drawn through `transform`, [`HAIRLINE_WIDTH`]
/// wide if thinner than [`HAIRLINE_PIXELS`].
fn kurbo_stroke(style: &StrokeStyle, transform: Affine, path: &BezPath) -> Stroke {
    // How much the matrix scales lengths, on average over directions.
    let [a, b, c, d, _, _] = transform.as_coeffs();
    let scale = (a * d - b * c).abs().sqrt();
    let mut width = f64::from(style.width);
    if scale > 0.0 && width * scale < HAIRLINE_PIXELS {
        width = HAIRLINE_WIDTH / scale;
    }
    let cap = match style.cap {
        LineCap::Butt => Cap::Butt,
        LineCap::Round => Cap::Round,
        LineCap::Square => Cap::Square,
    };
    let join = match style.join {
        LineJoin::Bevel => Join::Bevel,
        LineJoin::Miter => Join::Miter,
        LineJoin::Round => Join::Round,
    };
    // A pattern with a negative entry, all gaps, or no length draws solid.
    let has_negative = style.dash.array.iter().any(|&length| length < 0.0);
    let pattern: Vec<f64> =
        if has_negative { Vec::new() } else { style.dash.array.iter().map(|&length| f64::from(length)).collect() };
    let period: f64 = pattern.iter().sum();
    // Dashes so fine that the path would split into more pieces than
    // anyone can see draw a solid line instead, rather than run out of
    // memory.
    let pieces = control_length(path) / period * f64::from(u32::try_from(pattern.len()).unwrap_or(u32::MAX));
    let dashed = period > 0.0 && pieces <= MAX_DASHES;
    Stroke {
        dash_offset: f64::from(style.dash.phase),
        dash_pattern: if dashed { pattern.into() } else { kurbo::Dashes::new() },
        end_cap: cap,
        join,
        miter_limit: f64::from(style.miter_limit),
        start_cap: cap,
        width,
    }
}

/// The outline of `path` stroked with `style`, within `tolerance` in the
/// path's own space. kurbo can offset a tight cusp into NaNs, which would
/// make the whole outline vanish; the path flattened to lines, with no
/// curves to offset, strokes then instead.
fn stroke_outline(path: &BezPath, style: &Stroke, tolerance: f64) -> BezPath {
    if style.dash_pattern.is_empty()
        && let Some((lines, rest)) = split_closed_lines(path)
    {
        // A closed line strokes as an open one: its joins, a full turn at
        // either end, become caps, round for a round join and flat for
        // the others, which cut a full turn off as a bevel. Its outline
        // then covers the line once, not twice, which coverage by area
        // would add up to twice the ink at its edges.
        let cap = if style.join == Join::Round { Cap::Round } else { Cap::Butt };
        let open = Stroke { end_cap: cap, start_cap: cap, ..style.clone() };
        let mut outline = stroke_outline(&rest, style, tolerance);
        outline.extend(stroke_outline(&lines, &open, tolerance));
        return outline;
    }
    let outline = kurbo::stroke(path, style, &kurbo::StrokeOpts::default(), tolerance);
    if outline.is_finite() {
        return outline;
    }
    let mut lines = BezPath::new();
    kurbo::flatten(path, tolerance, |element| lines.push(element));
    kurbo::stroke(&lines, style, &kurbo::StrokeOpts::default(), tolerance)
}

/// `path`'s closed subpaths of a single line segment, as open lines, and
/// the rest of it; `None` if it has no such subpath.
fn split_closed_lines(path: &BezPath) -> Option<(BezPath, BezPath)> {
    let (mut lines, mut rest) = (BezPath::new(), BezPath::new());
    let mut subpath: Vec<PathEl> = Vec::new();
    let flush = |subpath: &mut Vec<PathEl>, lines: &mut BezPath, rest: &mut BezPath| {
        match subpath.as_slice() {
            [PathEl::MoveTo(from), PathEl::LineTo(to), PathEl::ClosePath] if from != to => {
                lines.move_to(*from);
                lines.line_to(*to);
            }
            elements => elements.iter().for_each(|&element| rest.push(element)),
        }
        subpath.clear();
    };
    for &element in path.elements() {
        if matches!(element, PathEl::MoveTo(_)) {
            flush(&mut subpath, &mut lines, &mut rest);
        }
        subpath.push(element);
    }
    flush(&mut subpath, &mut lines, &mut rest);
    (!lines.is_empty()).then_some((lines, rest))
}

/// The length of `path`'s control polygon, which is never shorter than
/// the path itself.
fn control_length(path: &BezPath) -> f64 {
    path.segments()
        .map(|segment| {
            let points: Vec<kurbo::Point> = match segment {
                kurbo::PathSeg::Line(line) => vec![line.p0, line.p1],
                kurbo::PathSeg::Quad(quad) => vec![quad.p0, quad.p1, quad.p2],
                kurbo::PathSeg::Cubic(cubic) => vec![cubic.p0, cubic.p1, cubic.p2, cubic.p3],
            };
            points.windows(2).map(|pair| pair[0].distance(pair[1])).sum::<f64>()
        })
        .sum()
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::content::shading::ColorStop;
    use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, Stream};

    use super::*;

    const WHITE: Rgba = Rgba { a: 1.0, b: 1.0, g: 1.0, r: 1.0 };

    /// A 200 by 100 point crop box whose lower left corner is at (10, 20).
    const CROP: Rect = Rect { x0: 10.0, x1: 210.0, y0: 20.0, y1: 120.0 };

    #[test]
    fn test_rotation_maps_the_page_corners() {
        let point = |x, y| Point { x, y };
        // Where the crop box's lower left and upper right corners land.
        let cases = [
            (0, (200, 100), point(0.0, 100.0), point(200.0, 0.0)),
            (90, (100, 200), point(0.0, 0.0), point(100.0, 200.0)),
            (180, (200, 100), point(200.0, 0.0), point(0.0, 100.0)),
            (270, (100, 200), point(100.0, 200.0), point(0.0, 0.0)),
        ];
        for (rotation, size, lower_left, upper_right) in cases {
            let geometry = page_geometry(CROP, rotation, 1.0).unwrap();
            assert_eq!((geometry.width, geometry.height), size, "rotation {rotation}");
            assert_eq!(geometry.transform.apply(point(10.0, 20.0)), lower_left, "rotation {rotation}");
            assert_eq!(geometry.transform.apply(point(210.0, 120.0)), upper_right, "rotation {rotation}");
        }
    }

    #[test]
    fn test_pixel_size_rounds_off_a_float_error() {
        let letter = Rect { x0: 0.0, x1: 612.0, y0: 0.0, y1: 792.0 };
        let geometry = page_geometry(letter, 0, 150.0 / POINTS_PER_INCH).unwrap();
        assert_eq!((geometry.width, geometry.height), (1275, 1650));
    }

    #[test]
    fn test_huge_page_is_an_error() {
        let huge = Rect { x0: 0.0, x1: 1.0e7, y0: 0.0, y1: 10.0 };
        assert!(matches!(page_geometry(huge, 0, 1.0), Err(Error::Limit(_))));
    }

    #[test]
    fn test_page_over_the_pixel_cap_is_refused() {
        let mut store = Store::new(Limits::default().with_max_page_pixels(100));
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), Vec::new())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let options = RenderOptions { background: WHITE, dpi: POINTS_PER_INCH };
        assert!(
            matches!(render_page(&store, &page, &options), Err(Error::Limit(exceeded)) if exceeded.kind == LimitKind::PagePixels)
        );
    }

    #[test]
    fn test_layer_budget_always_allows_the_first_layer() {
        let budget = 1024;
        assert!(fits_budget(0, budget + 1, budget));
        assert!(fits_budget(budget - 16, 16, budget));
        assert!(!fits_budget(budget, 16, budget));
        assert!(!fits_budget(budget - 8, 16, budget));
    }

    #[test]
    fn test_mask_past_the_budget_is_dropped() {
        // A 2 by 2 canvas is four bytes a mask, so the budget holds one.
        let mut rasterizer = Rasterizer::new(2, 2, &Limits::default().with_max_mask_bytes(4)).unwrap();
        let start = MaskStart::new(None, Rgba { a: 1.0, b: 0.0, g: 0.0, r: 0.0 }, MaskKind::Alpha);
        let make_mask = |rasterizer: &mut Rasterizer| {
            rasterizer.begin_mask(&start);
            rasterizer.end_mask()
        };
        assert!(make_mask(&mut rasterizer).is_some());
        assert_eq!(rasterizer.mask_bytes, 4);
        assert!(make_mask(&mut rasterizer).is_none());
        assert_eq!(rasterizer.masks.len(), 1);
        // The canvas the mask interrupted is restored either way.
        assert!(rasterizer.mask_canvases.is_empty());
    }

    #[test]
    fn test_groups_pushed_and_popped_balance_their_layers() {
        let mut rasterizer = Rasterizer::new(2, 2, &Limits::default()).unwrap();
        let group = Group::new(1.0, BlendMode::Normal, None, false);
        for _ in 0..3 {
            rasterizer.push_group(&group);
        }
        // A 2 by 2 canvas is four pixels, 16 bytes a layer.
        assert_eq!(rasterizer.groups, [OpenGroup::Layer(RGBA * 4); 3]);
        assert_eq!(rasterizer.layer_bytes, RGBA * 4 * 3);
        // A group blended alone costs no layer.
        rasterizer.push_group(&Group::new(1.0, BlendMode::Multiply, None, true));
        assert_eq!(rasterizer.layer_bytes, RGBA * 4 * 3);
        for _ in 0..4 {
            rasterizer.pop_group();
        }
        assert_eq!(rasterizer.groups.len(), 0);
        assert_eq!(rasterizer.layer_bytes, 0);
    }

    #[test]
    fn test_square_is_drawn_bottom_left() {
        let mut store = Store::new(Limits::default());
        let contents =
            store.insert(Object::Stream(Stream::new(Dictionary::new(), b"1 0 0 rg 0 0 50 50 re f".to_vec())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        let pixel = |x: u32, y: u32| {
            let at = ((y * bitmap.width + x) * 4) as usize;
            bitmap.data[at..at + 4].to_vec()
        };
        assert_eq!((bitmap.width, bitmap.height), (100, 100));
        assert_eq!(pixel(10, 90), [255, 0, 0, 255]);
        assert_eq!(pixel(90, 10), [255, 255, 255, 255]);
    }

    #[test]
    fn test_luminosity_mask_hides_what_its_group_leaves_dark() {
        // The mask's group paints the left half white over the default
        // black backdrop, so a red page fill shows only on the left.
        let mut store = Store::new(Limits::default());
        let group = Dictionary::from_iter([
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Form"))),
            (Name::from(b"BBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
        ]);
        let group = store.insert(Object::Stream(Stream::new(group, b"1 g 0 0 50 100 re f".to_vec())));
        let mask = Dictionary::from_iter([
            (Name::from(b"S"), Object::Name(Name::from(b"Luminosity"))),
            (Name::from(b"G"), Object::Reference(group)),
        ]);
        let state = Dictionary::from_iter([(Name::from(b"SMask"), Object::Dictionary(mask))]);
        let states = Dictionary::from_iter([(Name::from(b"M"), Object::Dictionary(state))]);
        let resources = Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))]);
        let contents =
            store.insert(Object::Stream(Stream::new(Dictionary::new(), b"/M gs 1 0 0 rg 0 0 100 100 re f".to_vec())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        let pixel = |x: u32, y: u32| {
            let at = ((y * bitmap.width + x) * 4) as usize;
            bitmap.data[at..at + 4].to_vec()
        };
        assert_eq!(pixel(25, 50), [255, 0, 0, 255]);
        assert_eq!(pixel(75, 50), [255, 255, 255, 255]);
    }

    #[test]
    fn test_mask_drawn_in_its_box_lines_up_with_the_page() {
        // A white backdrop shows the red fill everywhere but the black
        // square the group paints, at x 20..40 and y 20..60 of its box.
        let mut store = Store::new(Limits::default());
        let group = Dictionary::from_iter([
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Form"))),
            (Name::from(b"BBox"), Object::Array([20, 20, 60, 60].map(Object::Integer).to_vec())),
        ]);
        let group = store.insert(Object::Stream(Stream::new(group, b"0 g 20 20 20 40 re f".to_vec())));
        let mask = Dictionary::from_iter([
            (Name::from(b"S"), Object::Name(Name::from(b"Luminosity"))),
            (Name::from(b"G"), Object::Reference(group)),
            (Name::from(b"BC"), Object::Array(vec![Object::Integer(1)])),
        ]);
        let state = Dictionary::from_iter([(Name::from(b"SMask"), Object::Dictionary(mask))]);
        let states = Dictionary::from_iter([(Name::from(b"M"), Object::Dictionary(state))]);
        let resources = Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))]);
        let contents =
            store.insert(Object::Stream(Stream::new(Dictionary::new(), b"/M gs 1 0 0 rg 0 0 100 100 re f".to_vec())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        let pixel = |x: u32, y: u32| {
            let at = ((y * bitmap.width + x) * 4) as usize;
            bitmap.data[at..at + 4].to_vec()
        };
        let red = [255, 0, 0, 255];
        assert_eq!(pixel(30, 60), [255, 255, 255, 255]);
        assert_eq!(pixel(50, 60), red);
        assert_eq!(pixel(30, 10), red);
        assert_eq!(pixel(10, 60), red);
    }

    #[test]
    fn test_mask_set_under_a_clip_masks_and_is_not_reused_wider() {
        // The mask's group lights the page's lower half. Set first under a
        // clip to the left half, then again unclipped, it must mask both
        // times, and the second must reach the right half too.
        let mut store = Store::new(Limits::default());
        let group = Dictionary::from_iter([
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Form"))),
            (Name::from(b"BBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
        ]);
        let group = store.insert(Object::Stream(Stream::new(group, b"1 g 0 0 100 50 re f".to_vec())));
        let mask = Dictionary::from_iter([
            (Name::from(b"S"), Object::Name(Name::from(b"Luminosity"))),
            (Name::from(b"G"), Object::Reference(group)),
        ]);
        let state = Dictionary::from_iter([(Name::from(b"SMask"), Object::Dictionary(mask))]);
        let states = Dictionary::from_iter([(Name::from(b"M"), Object::Dictionary(state))]);
        let resources = Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))]);
        let contents = b"q 0 0 50 100 re W n /M gs 1 0 0 rg 0 0 100 100 re f Q q /M gs 0 0 1 rg 0 0 100 100 re f Q";
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), contents.to_vec())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        let pixel = |x: u32, y: u32| {
            let at = ((y * bitmap.width + x) * 4) as usize;
            bitmap.data[at..at + 4].to_vec()
        };
        // The upper half stays white; the lower half ends blue throughout.
        assert_eq!(pixel(25, 25), [255, 255, 255, 255]);
        assert_eq!(pixel(75, 25), [255, 255, 255, 255]);
        assert_eq!(pixel(25, 75), [0, 0, 255, 255]);
        assert_eq!(pixel(75, 75), [0, 0, 255, 255]);
    }

    /// `contents` drawn on a 100 by 100 point page at 72 dpi, with a
    /// state `/G` that fills at half alpha; the pixels at `points`.
    fn draw_pixels(contents: &[u8], points: &[(u32, u32)]) -> Vec<Vec<u8>> {
        let mut store = Store::new(Limits::default());
        let state = Dictionary::from_iter([(Name::from(b"ca"), Object::Real(0.5))]);
        let states = Dictionary::from_iter([(Name::from(b"G"), Object::Dictionary(state))]);
        let resources = Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))]);
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), contents.to_vec())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        points
            .iter()
            .map(|&(x, y)| {
                let at = ((y * bitmap.width + x) * 4) as usize;
                bitmap.data[at..at + 4].to_vec()
            })
            .collect()
    }

    #[test]
    fn test_rectangle_clip_holds_a_fill_that_reaches_past_it() {
        let [inside, outside] = [(25, 75), (75, 25)];
        let plain = draw_pixels(b"10 10 30 30 re W n 1 0 0 rg 0 0 100 100 re f", &[inside, outside]);
        assert_eq!(plain, [vec![255, 0, 0, 255], vec![255, 255, 255, 255]]);
        // Half alpha draws in a layer, which the clip must still bound.
        let layered = draw_pixels(b"10 10 30 30 re W n /G gs 1 0 0 rg 0 0 100 100 re f", &[inside, outside]);
        assert_eq!(layered[1], [255, 255, 255, 255]);
        assert_ne!(layered[0], [255, 255, 255, 255]);
    }

    #[test]
    fn test_blend_mode_applies_to_its_object_only() {
        let mut store = Store::new(Limits::default());
        let state = Dictionary::from_iter([(Name::from(b"BM"), Object::Name(Name::from(b"Multiply")))]);
        let states = Dictionary::from_iter([(Name::from(b"B"), Object::Dictionary(state))]);
        let resources = Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))]);
        // Red multiplied over blue is black; the green after `Q` is drawn
        // normally.
        let content = b"0 0 1 rg 0 0 100 100 re f q /B gs 1 0 0 rg 0 0 50 100 re f Q 0 1 0 rg 50 0 50 100 re f";
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), content.to_vec())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        let pixel = |x: u32| {
            let at = ((50 * bitmap.width + x) * 4) as usize;
            bitmap.data[at..at + 4].to_vec()
        };
        assert_eq!(pixel(25), [0, 0, 0, 255]);
        assert_eq!(pixel(75), [0, 255, 0, 255]);
    }

    /// The middle pixel of a red page that draws, at half alpha if
    /// `half`, a form whose group is isolated if `isolated` and which
    /// multiplies a mid gray over everything.
    fn group_over_red(isolated: bool, half: bool) -> [u8; 4] {
        let mut store = Store::new(Limits::default());
        let state = |key: &[u8], value: Object| {
            let state = Dictionary::from_iter([(Name::from(key), value)]);
            let states = Dictionary::from_iter([(Name::from(b"S"), Object::Dictionary(state))]);
            Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))])
        };
        let group = Dictionary::from_iter([(Name::from(b"I"), Object::Boolean(isolated))]);
        let form_dict = Dictionary::from_iter([
            (Name::from(b"BBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Group"), Object::Dictionary(group)),
            (Name::from(b"Resources"), Object::Dictionary(state(b"BM", Object::Name(Name::from(b"Multiply"))))),
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Form"))),
        ]);
        let form = store.insert(Object::Stream(Stream::new(form_dict, b"/S gs 0.5 g 0 0 100 100 re f".to_vec())));
        let alpha = if half { 0.5 } else { 1.0 };
        let mut resources = state(b"ca", Object::Real(alpha));
        let forms = Dictionary::from_iter([(Name::from(b"F"), Object::Reference(form))]);
        resources.insert(b"XObject", Object::Dictionary(forms));
        let contents = b"1 0 0 rg 0 0 100 100 re f /S gs /F Do".to_vec();
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), contents)));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        let at = ((50 * bitmap.width + 50) * 4) as usize;
        bitmap.data[at..at + 4].try_into().unwrap()
    }

    /// What [`rich_black_pixel`] draws.
    struct RichBlack<'a> {
        /// The space a form drawing the rich black blends in, if one does.
        form_space: Option<&'a [u8]>,
        /// Whether a graphics state, never set, overprints.
        overprint: bool,
        /// The space the page group blends in.
        space: &'a [u8],
        /// Whether the page is filled white first.
        white_under: bool,
    }

    /// The middle pixel of a white page filled with rich black, every ink
    /// near full, at half alpha, as `scene` has it drawn.
    fn rich_black_pixel(scene: &RichBlack<'_>) -> [u8; 4] {
        let mut store = Store::new(Limits::default());
        let group = |space: &[u8]| {
            Object::Dictionary(Dictionary::from_iter([
                (Name::from(b"CS"), Object::Name(Name::from(space))),
                (Name::from(b"S"), Object::Name(Name::from(b"Transparency"))),
            ]))
        };
        let half = Dictionary::from_iter([(Name::from(b"ca"), Object::Real(0.5))]);
        let mut states = Dictionary::from_iter([(Name::from(b"S"), Object::Dictionary(half))]);
        if scene.overprint {
            let overprint = Dictionary::from_iter([(Name::from(b"OP"), Object::Boolean(true))]);
            states.insert(b"O", Object::Dictionary(overprint));
        }
        let mut resources = Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))]);
        let fill = b"/S gs 0.75 0.68 0.67 0.9 k 0 0 100 100 re f".to_vec();
        let mut content = if scene.white_under { b"1 g 0 0 100 100 re f ".to_vec() } else { Vec::new() };
        match scene.form_space {
            Some(form_space) => {
                let form_dict = Dictionary::from_iter([
                    (Name::from(b"BBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
                    (Name::from(b"Group"), group(form_space)),
                    (Name::from(b"Resources"), Object::Dictionary(resources.clone())),
                    (Name::from(b"Subtype"), Object::Name(Name::from(b"Form"))),
                ]);
                let form = store.insert(Object::Stream(Stream::new(form_dict, fill)));
                let forms = Dictionary::from_iter([(Name::from(b"F"), Object::Reference(form))]);
                resources.insert(b"XObject", Object::Dictionary(forms));
                content.extend_from_slice(b"/F Do");
            }
            None => content.extend_from_slice(&fill),
        }
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), content)));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"Group"), group(scene.space)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        let at = ((50 * bitmap.width + 50) * 4) as usize;
        bitmap.data[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn test_rich_black_at_half_alpha_is_mid_gray_whatever_the_page_blends_in() {
        // Half way from white to a black near zero. Were the inks added
        // plainly it would be near black, as half of each still is a lot.
        let page = RichBlack { form_space: None, overprint: false, space: b"DeviceCMYK", white_under: true };
        let scenes = [
            RichBlack { space: b"DeviceRGB", ..page },
            RichBlack { white_under: false, ..page },
            RichBlack { overprint: true, white_under: false, ..page },
            RichBlack { overprint: true, form_space: Some(b"DeviceRGB"), ..page },
            page,
        ];
        for scene in &scenes {
            let [r, g, b, a] = rich_black_pixel(scene);
            assert!([r, g, b].iter().all(|channel| (127..=136).contains(channel)) && a == 255, "{:?}", [r, g, b, a]);
        }
    }

    /// The middle pixel of a page filled cyan, then half black under
    /// overprinting in mode `mode`.
    fn black_over_cyan_pixel(mode: i64) -> [u8; 4] {
        let mut store = Store::new(Limits::default());
        let overprint = Dictionary::from_iter([
            (Name::from(b"OP"), Object::Boolean(true)),
            (Name::from(b"OPM"), Object::Integer(mode)),
        ]);
        let states = Dictionary::from_iter([(Name::from(b"O"), Object::Dictionary(overprint))]);
        let content = b"1 0 0 0 k 0 0 100 100 re f /O gs 0 0 0 0.5 k 0 0 100 100 re f".to_vec();
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), content)));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (
                Name::from(b"Resources"),
                Object::Dictionary(Dictionary::from_iter([(Name::from(b"ExtGState"), Object::Dictionary(states))])),
            ),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        let at = ((50 * bitmap.width + 50) * 4) as usize;
        bitmap.data[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn test_overprint_mode_1_keeps_the_inks_a_color_leaves_at_zero() {
        // The cyan a press prints, (0, 174, 239), stays under the black.
        let [r, g, b, _] = black_over_cyan_pixel(1);
        assert!(r < 8 && (60..=90).contains(&g) && (125..=150).contains(&b), "{:?}", [r, g, b]);
        // Mode 0 paints every ink, so the black knocks the cyan out.
        let [r, g, b, _] = black_over_cyan_pixel(0);
        assert!([r, g, b].iter().all(|channel| (140..=156).contains(channel)), "{:?}", [r, g, b]);
    }

    #[test]
    fn test_group_not_isolated_blends_with_what_lies_below() {
        // Gray multiplied over red is a dark red, then half of it shows
        // over the red: a gray that blended with nothing would tint the
        // red with gray instead.
        let [r, g, b, a] = group_over_red(false, true);
        assert!((190..=193).contains(&r), "{r}");
        assert_eq!([g, b, a], [0, 0, 255]);
    }

    #[test]
    fn test_isolated_group_blends_with_nothing_below() {
        // Multiplied over nothing, the gray stays gray and covers the red.
        let [r, g, b, a] = group_over_red(true, false);
        assert!([r, g, b].iter().all(|channel| (127..=128).contains(channel)), "{r} {g} {b}");
        assert_eq!(a, 255);
    }

    #[test]
    fn test_tiling_copies_land_on_truncated_pixels() {
        // A 10 point cell, red on its left half, at 1.05 pixels a point: a
        // step is 10.5 pixels. The cell's red edge at 5.25 leaves pixel 5
        // a quarter red, and the next copy, truncated to pixel 10 rather
        // than 10.5, keeps that quarter at pixel 15.
        let mut store = Store::new(Limits::default());
        let mut cell = Dictionary::from_iter([
            (Name::from(b"PatternType"), Object::Integer(1)),
            (Name::from(b"PaintType"), Object::Integer(1)),
            (Name::from(b"XStep"), Object::Integer(10)),
            (Name::from(b"YStep"), Object::Integer(10)),
        ]);
        cell.insert(b"BBox", Object::Array([0, 0, 10, 10].map(Object::Integer).to_vec()));
        let cell = store.insert(Object::Stream(Stream::new(cell, b"1 0 0 rg 0 0 5 10 re f".to_vec())));
        let patterns = Dictionary::from_iter([(Name::from(b"P"), Object::Reference(cell))]);
        let resources = Dictionary::from_iter([(Name::from(b"Pattern"), Object::Dictionary(patterns))]);
        let content = b"/Pattern cs /P scn 0 0 100 100 re f";
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), content.to_vec())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let options = RenderOptions { background: WHITE, dpi: POINTS_PER_INCH * 1.05 };
        let bitmap = render_page(&store, &page, &options).unwrap();
        let green = |x: u32| bitmap.data[((50 * bitmap.width + x) * 4 + 1) as usize];
        for edge in [5, 15] {
            assert!((170..215).contains(&green(edge)), "pixel {edge}: {}", green(edge));
        }
        assert_eq!(green(14), 0);
        assert_eq!(green(16), u8::MAX);
    }

    #[test]
    fn test_tiling_cell_repeats_every_step() {
        // A 10 by 10 cell with a red 5 by 5 square at its lower left,
        // filling the page.
        let mut store = Store::new(Limits::default());
        let mut cell = Dictionary::from_iter([
            (Name::from(b"PatternType"), Object::Integer(1)),
            (Name::from(b"PaintType"), Object::Integer(1)),
            (Name::from(b"XStep"), Object::Integer(10)),
            (Name::from(b"YStep"), Object::Integer(10)),
        ]);
        cell.insert(b"BBox", Object::Array([0, 0, 10, 10].map(Object::Integer).to_vec()));
        let cell = store.insert(Object::Stream(Stream::new(cell, b"1 0 0 rg 0 0 5 5 re f".to_vec())));
        let patterns = Dictionary::from_iter([(Name::from(b"P"), Object::Reference(cell))]);
        let resources = Dictionary::from_iter([(Name::from(b"Pattern"), Object::Dictionary(patterns))]);
        let content = b"/Pattern cs /P scn 0 0 100 100 re f";
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), content.to_vec())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        // Device rows run down, so the page's bottom row is row 99.
        let pixel = |x: u32, y: u32| {
            let at = ((y * bitmap.width + x) * 4) as usize;
            bitmap.data[at..at + 4].to_vec()
        };
        for x in [2, 12, 92] {
            assert_eq!(pixel(x, 97), [255, 0, 0, 255], "{x}");
            assert_eq!(pixel(x + 5, 97), [255, 255, 255, 255], "{x}");
            assert_eq!(pixel(x, 92), [255, 255, 255, 255], "{x}");
        }
        assert_eq!(pixel(52, 7), [255, 0, 0, 255]);
    }

    #[test]
    fn test_tiling_cell_paints_with_the_alphas_where_it_fills() {
        // A cell that strokes a red band over its middle and fills a blue
        // square at its lower left, filled with stroke alpha 0 and fill
        // alpha one half: the band is gone and the square half blue, once.
        let mut store = Store::new(Limits::default());
        let mut cell = Dictionary::from_iter([
            (Name::from(b"PatternType"), Object::Integer(1)),
            (Name::from(b"PaintType"), Object::Integer(1)),
            (Name::from(b"XStep"), Object::Integer(10)),
            (Name::from(b"YStep"), Object::Integer(10)),
        ]);
        cell.insert(b"BBox", Object::Array([0, 0, 10, 10].map(Object::Integer).to_vec()));
        let program = b"1 0 0 RG 2 w 0 6 m 10 6 l S 0 0 1 rg 0 0 3 3 re f".to_vec();
        let cell = store.insert(Object::Stream(Stream::new(cell, program)));
        let patterns = Dictionary::from_iter([(Name::from(b"P"), Object::Reference(cell))]);
        let alphas =
            Dictionary::from_iter([(Name::from(b"CA"), Object::Integer(0)), (Name::from(b"ca"), Object::Real(0.5))]);
        let states = Dictionary::from_iter([(Name::from(b"G"), Object::Dictionary(alphas))]);
        let resources = Dictionary::from_iter([
            (Name::from(b"ExtGState"), Object::Dictionary(states)),
            (Name::from(b"Pattern"), Object::Dictionary(patterns)),
        ]);
        let content = b"/G gs /Pattern cs /P scn 0 0 100 100 re f";
        let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), content.to_vec())));
        let dict = Dictionary::from_iter([
            (Name::from(b"Contents"), Object::Reference(contents)),
            (Name::from(b"MediaBox"), Object::Array([0, 0, 100, 100].map(Object::Integer).to_vec())),
            (Name::from(b"Resources"), Object::Dictionary(resources)),
        ]);
        let page = Page { dict, id: ObjectId::new(1, 0) };
        let bitmap = render_page(&store, &page, &RenderOptions { background: WHITE, dpi: POINTS_PER_INCH }).unwrap();
        let pixel = |x: u32, y: u32| {
            let at = ((y * bitmap.width + x) * 4) as usize;
            bitmap.data[at..at + 4].to_vec()
        };
        // Row 94 is the band at y = 6; row 98 is inside the square.
        assert_eq!(pixel(5, 94), [255, 255, 255, 255]);
        let square = pixel(1, 98);
        assert!(square[0].abs_diff(128) <= 2 && square[2] == 255, "{square:?}");
    }

    #[test]
    fn test_mesh_blends_corner_colors_inside_its_triangles() {
        let vertex =
            |x: f32, y: f32, r: f32, b: f32| MeshVertex { color: Rgba { a: 1.0, b, g: 0.0, r }, point: Point { x, y } };
        // Red on the left edge, blue on the right, over an 8 by 4 canvas;
        // only the lower left triangle of the square is filled.
        let triangle = [vertex(0.0, 0.0, 1.0, 0.0), vertex(8.0, 4.0, 0.0, 1.0), vertex(0.0, 4.0, 1.0, 0.0)];
        let placed =
            rasterize_mesh(&[triangle], |[r, g, b]| [r, g, b].map(unit_to_byte), Transform::IDENTITY, None, [8, 4])
                .unwrap();
        assert_eq!((placed.pixmap.width(), placed.pixmap.height()), (8, 4));
        let data = placed.pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied);
        let pixel = |x: usize, y: usize| &data[(y * 8 + x) * RGBA..][..RGBA];
        let left = pixel(0, 3);
        assert!(left[0] > 200 && left[2] < 50 && left[3] == u8::MAX, "{left:?}");
        // Its center is 0.81 of the way to the blue corner.
        let right = pixel(6, 3);
        assert!(right[2] > 180 && right[0] < 80, "{right:?}");
        // Above the diagonal is outside the triangle.
        assert_eq!(pixel(7, 0)[3], 0);
    }

    #[test]
    fn test_mesh_paints_only_inside_its_area() {
        // A red square mesh over the whole 8 by 8 canvas, painted through
        // the area x 2..4, y 2..4.
        let red = |x: f32, y: f32| MeshVertex { color: Rgba { a: 1.0, b: 0.0, g: 0.0, r: 1.0 }, point: Point { x, y } };
        let triangles =
            vec![[red(0.0, 0.0), red(8.0, 0.0), red(0.0, 8.0)], [red(8.0, 0.0), red(8.0, 8.0), red(0.0, 8.0)]];
        let shading = Shading {
            background: None,
            bbox: None,
            extend: [false; 2],
            geometry: ShadingGeometry::Mesh(triangles),
            stops: Vec::new(),
        };
        let mut area = Path::default();
        area.rectangle(Rectangle { height: 2.0, width: 2.0, x: 2.0, y: 2.0 });
        let clip = ClipPath::new(&area, FillRule::NonZero, Transform::IDENTITY);
        let mut rasterizer = Rasterizer::new(8, 8, &Limits::default()).unwrap();
        let _ = rasterizer.fill_shading(&FillShading::new(&shading, Some(clip), 1.0, Transform::IDENTITY));
        let bitmap = rasterizer.finish(WHITE);
        let pixel = |x: usize, y: usize| &bitmap.data[(y * 8 + x) * RGBA..][..RGBA];
        assert_eq!(pixel(3, 3), [255, 0, 0, 255]);
        assert_eq!(pixel(6, 6), [255, 255, 255, 255]);
    }

    #[test]
    fn test_rectangle_clip_snaps_out_to_whole_pixels() {
        // A border 1.48 pixels tall covers both rows it touches in full,
        // and an edge a rounding error past a boundary stays on it.
        let snapped = pixel_snapped(KurboRect::new(10.2, 1075.35, 30.000_4, 1076.83));
        assert_eq!(snapped, KurboRect::new(10.0, 1075.0, 30.0, 1077.0));
    }

    #[test]
    fn test_large_enlargement_smooths_only_when_asked() {
        let enlarged = Transform { a: 100.0, d: 100.0, ..Transform::IDENTITY };
        assert!(matches!(image_quality(enlarged, [10, 10], false), ImageQuality::Low));
        assert!(matches!(image_quality(enlarged, [10, 10], true), ImageQuality::Medium));
        // At its own size, an image is never smoothed.
        assert!(matches!(image_quality(Transform::IDENTITY, [1072, 1482], true), ImageQuality::Low));
        // A scan grown by a single pixel across is.
        let grown = Transform { a: 1073.0 / 1072.0, ..Transform::IDENTITY };
        assert!(matches!(image_quality(grown, [1072, 1482], false), ImageQuality::Medium));
    }

    #[test]
    fn test_path_clip_bounds_what_a_shading_reaches() {
        // A square from (1, 1) to (3, 3), sheared into a parallelogram
        // from x 2 to 6, which a rectangle cannot hold.
        let mut square = Path::default();
        square.rectangle(Rectangle { height: 2.0, width: 2.0, x: 1.0, y: 1.0 });
        let shear = Transform { a: 1.0, b: 0.0, c: 1.0, d: 1.0, e: 0.0, f: 0.0 };
        let mut rasterizer = Rasterizer::new(8, 8, &Limits::default()).unwrap();
        assert_eq!(rasterizer.reach(None), None);
        rasterizer.push_clip(&ClipPath::new(&square, FillRule::NonZero, shear));
        assert_eq!(rasterizer.reach(None), Some(KurboRect::new(2.0, 1.0, 6.0, 3.0)));
    }

    #[test]
    fn test_axial_takes_the_stop_at_or_before_each_pixel() {
        // Red to blue from x = 0 to 10, on a 12 by 1 white canvas: a pixel
        // just short of the end is still red, as the table is not blended.
        let axial = Axial { end: Point { x: 10.0, y: 0.0 }, start: Point { x: 0.0, y: 0.0 } };
        let stop = |offset: f32, r: f32, b: f32| ColorStop { color: Rgba { a: 1.0, b, g: 0.0, r }, offset };
        let pixels = |extend: [bool; 2]| {
            let shading = Shading {
                background: None,
                bbox: None,
                extend,
                geometry: ShadingGeometry::Axial(axial),
                stops: vec![stop(0.0, 1.0, 0.0), stop(1.0, 0.0, 1.0)],
            };
            let mut rasterizer = Rasterizer::new(12, 1, &Limits::default()).unwrap();
            let fill = FillShading::new(&shading, None, 1.0, Transform::IDENTITY);
            let _ = rasterizer.fill_shading(&fill);
            rasterizer.finish(WHITE).data
        };
        let pixel = |data: &[u8], x: usize| data[x * RGBA..][..RGBA].to_vec();
        let plain = pixels([false; 2]);
        assert_eq!(pixel(&plain, 9), [u8::MAX, 0, 0, u8::MAX]);
        assert_eq!(pixel(&plain, 11), [u8::MAX; RGBA]);
        assert_eq!(pixel(&pixels([false, true]), 11), [0, 0, u8::MAX, u8::MAX]);
    }

    #[test]
    fn test_axial_filling_a_rectangle_covers_its_edge_pixels_whole() {
        // Red filling y = 0.3 to 2.7 on a 1 by 4 canvas: the rows it
        // touches are red throughout, as a rectangle clips.
        let axial = Axial { end: Point { x: 1.0, y: 0.0 }, start: Point { x: 0.0, y: 0.0 } };
        let red = ColorStop { color: Rgba { a: 1.0, b: 0.0, g: 0.0, r: 1.0 }, offset: 0.0 };
        let shading = Shading {
            background: None,
            bbox: None,
            extend: [true; 2],
            geometry: ShadingGeometry::Axial(axial),
            stops: vec![red, ColorStop { offset: 1.0, ..red }],
        };
        let mut area = Path::default();
        area.rectangle(Rectangle { height: 2.4, width: 1.0, x: 0.0, y: 0.3 });
        let clip = ClipPath::new(&area, FillRule::NonZero, Transform::IDENTITY);
        let mut rasterizer = Rasterizer::new(1, 4, &Limits::default()).unwrap();
        let _ = rasterizer.fill_shading(&FillShading::new(&shading, Some(clip), 1.0, Transform::IDENTITY));
        let data = rasterizer.finish(WHITE).data;
        let red = [u8::MAX, 0, 0, u8::MAX];
        assert_eq!(data.as_chunks::<RGBA>().0, [red, red, red, [u8::MAX; RGBA]]);
    }

    #[test]
    fn test_axial_in_large_units_paints_across_the_whole_canvas() {
        // An axis 800,000 units long drawn 8 pixels long, as a slide in
        // EMUs is: the painted band must still cross the whole canvas.
        let axial = Axial { end: Point { x: 800_000.0, y: 0.0 }, start: Point { x: 0.0, y: 0.0 } };
        let red = ColorStop { color: Rgba { a: 1.0, b: 0.0, g: 0.0, r: 1.0 }, offset: 0.0 };
        let shading = Shading {
            background: None,
            bbox: None,
            extend: [false; 2],
            geometry: ShadingGeometry::Axial(axial),
            stops: vec![red, ColorStop { offset: 1.0, ..red }],
        };
        let scale = Transform { a: 1.0e-5, b: 0.0, c: 0.0, d: 1.0e-5, e: 0.0, f: 0.0 };
        let mut rasterizer = Rasterizer::new(8, 8, &Limits::default()).unwrap();
        let _ = rasterizer.fill_shading(&FillShading::new(&shading, None, 1.0, scale));
        let data = rasterizer.finish(WHITE).data;
        for row in 0..8 {
            assert_eq!(data[(row * 8 + 4) * RGBA..][..RGBA], [u8::MAX, 0, 0, u8::MAX], "row {row}");
        }
    }

    #[test]
    fn test_radial_extension_stops_short_of_endless() {
        // A point circle on the unit circle's edge, growing to radius
        // 0.99999 at the origin: the circles all but nest, so only one far
        // past the end sweeps back through the origin, which keeps the
        // color of the circle near t = 0.5 instead.
        const STOPS: u8 = 255;
        let radial = Radial {
            end: Point { x: 0.0, y: 0.0 },
            end_radius: 0.99999,
            start: Point { x: -0.6, y: -0.8 },
            start_radius: 0.0,
        };
        let stop = |offset: f32, r: f32, b: f32| ColorStop { color: Rgba { a: 1.0, b, g: 0.0, r }, offset };
        let shading = Shading {
            background: None,
            bbox: None,
            extend: [true, true],
            geometry: ShadingGeometry::Radial(radial),
            stops: (0..=STOPS).map(|step| f32::from(step) / f32::from(STOPS)).map(|t| stop(t, 1.0 - t, t)).collect(),
        };
        // Shading space scaled by 4 about the canvas center.
        let transform = Transform { a: 4.0, b: 0.0, c: 0.0, d: 4.0, e: 4.5, f: 4.5 };
        let placed = rasterize_radial(&radial, &shading, transform, None, [10, 10]).unwrap();
        let data = placed.pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied);
        let center = &data[(4 * 10 + 4) * RGBA..][..RGBA];
        assert!(center[0] > 100 && center[2] > 100, "{center:?}");
    }

    #[test]
    fn test_radial_paints_only_circles_it_reaches() {
        // A table of evenly spaced stops, as shadings are read into.
        const STOPS: u8 = 255;
        // From a circle of radius 1 at (2, 4) to one of radius 2 at (6, 4),
        // red to blue, on a 10 by 8 canvas.
        let radial = Radial {
            end: Point { x: 6.0, y: 4.0 },
            end_radius: 2.0,
            start: Point { x: 2.0, y: 4.0 },
            start_radius: 1.0,
        };
        let stop = |offset: f32, r: f32, b: f32| ColorStop { color: Rgba { a: 1.0, b, g: 0.0, r }, offset };
        let shading = |extend: [bool; 2]| Shading {
            background: None,
            bbox: None,
            extend,
            geometry: ShadingGeometry::Radial(radial),
            stops: (0..=STOPS).map(|step| f32::from(step) / f32::from(STOPS)).map(|t| stop(t, 1.0 - t, t)).collect(),
        };
        let pixel = |extend: [bool; 2], x: usize, y: usize| {
            let placed = rasterize_radial(&radial, &shading(extend), Transform::IDENTITY, None, [10, 8]).unwrap();
            assert_eq!((placed.pixmap.width(), placed.pixmap.height()), (10, 8));
            placed.pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied)[(y * 10 + x) * RGBA..][..RGBA].to_vec()
        };
        // Near the end circle's center is mostly the end color; past
        // either end, nothing unless that end extends.
        let near_end = pixel([false; 2], 6, 4);
        assert!(near_end[2] > near_end[0], "{near_end:?}");
        assert_eq!(pixel([false; 2], 9, 4)[3], 0);
        assert_eq!(pixel([false; 2], 0, 4)[3], 0);
        assert_eq!(pixel([true, false], 0, 4), [u8::MAX, 0, 0, u8::MAX]);
    }

    #[test]
    fn test_only_hairlines_change_width() {
        let line = BezPath::from_vec(vec![
            kurbo::PathEl::MoveTo(kurbo::Point::new(0.0, 0.0)),
            kurbo::PathEl::LineTo(kurbo::Point::new(10.0, 0.0)),
        ]);
        let width =
            |width: f32| kurbo_stroke(&StrokeStyle { width, ..StrokeStyle::default() }, Affine::IDENTITY, &line).width;
        // A third of a pixel stays thin, as fill-and-stroke text needs.
        assert!((width(0.33) - 0.33).abs() < 1.0e-6);
        assert!((width(0.05) - HAIRLINE_WIDTH).abs() < 1.0e-6);
    }

    #[test]
    fn test_dashes_too_fine_to_see_draw_solid() {
        let line = BezPath::from_vec(vec![
            kurbo::PathEl::MoveTo(kurbo::Point::new(0.0, 0.0)),
            kurbo::PathEl::LineTo(kurbo::Point::new(10_000.0, 0.0)),
        ]);
        let dashed = |length: f32| {
            let dash = crate::internal::content::ops::DashPattern { array: vec![length, length], phase: 0.0 };
            kurbo_stroke(&StrokeStyle { dash, ..StrokeStyle::default() }, Affine::IDENTITY, &line)
        };
        assert_eq!(dashed(10.0).dash_pattern.len(), 2);
        // Two hundred million pieces.
        assert!(dashed(1.0e-4).dash_pattern.is_empty());
    }

    #[test]
    fn test_negative_dash_draws_solid() {
        let line = BezPath::from_vec(vec![
            kurbo::PathEl::MoveTo(kurbo::Point::new(0.0, 0.0)),
            kurbo::PathEl::LineTo(kurbo::Point::new(100.0, 0.0)),
        ]);
        let dash = crate::internal::content::ops::DashPattern { array: vec![-3.0, 2.0], phase: 0.0 };
        let stroke = kurbo_stroke(&StrokeStyle { dash, ..StrokeStyle::default() }, Affine::IDENTITY, &line);
        assert!(stroke.dash_pattern.is_empty());
    }

    #[test]
    fn test_grid_fit_moves_image_edges_out_to_pixels() {
        // 10 pixels wide from x = 0.5, from y = 20.25 up to 0.25: row 0
        // at the top.
        let placed = Transform { a: 10.0, b: 0.0, c: 0.0, d: -20.0, e: 0.5, f: 20.25 };
        let fitted = grid_fit(placed, 10, 10, false).unwrap();
        let ends = [fitted.e, fitted.e + fitted.a * 10.0, fitted.f, fitted.f + fitted.d * 10.0];
        for (end, pixel) in ends.into_iter().zip([0.0, 11.0, 0.0, 21.0]) {
            assert!((end - pixel).abs() < 1.0e-4, "{ends:?}");
        }
        // An image drawn row for row is fitted from its last row: one whose
        // bottom lands a rounding error short of row 1200 keeps its 1050
        // rows.
        let image = Transform { a: 1125.0, b: 0.0, c: 0.0, d: -1050.0, e: 75.0, f: 1_199.999_9 };
        let fitted = grid_fit(image, 1125, 1050, true).unwrap();
        let (top, bottom) = (fitted.f, fitted.f + fitted.d * 1050.0);
        assert!((top - 150.0).abs() < 1.0e-3 && (bottom - 1200.0).abs() < 1.0e-3, "{top} {bottom}");
        // A scaled one from its first row: a mask whose top lands a rounding
        // error short of row 32 starts on row 31 and grows a row, though its
        // bottom lies on a boundary.
        let mask = Transform { a: 1136.0, b: 0.0, c: 0.0, d: -1546.0, e: 64.0, f: 1_577.999_9 };
        let fitted = grid_fit(mask, 2272, 3092, false).unwrap();
        let (top, bottom) = (fitted.f, fitted.f + fitted.d * 3092.0);
        assert!((top - 31.0).abs() < 1.0e-3 && (bottom - 1578.0).abs() < 1.0e-3, "{top} {bottom}");
        // A rotated image is left alone.
        let rotated = Transform { a: 0.0, b: 10.0, c: -10.0, d: 0.0, e: 0.5, f: 0.5 };
        assert_eq!(grid_fit(rotated, 10, 10, false), None);
    }

    #[test]
    fn test_halved_image_keeps_its_grid_fitted_height() {
        // 3147 rows at half scale fit to 1574 pixels, a step that f32
        // multiplies back to just over 1574.
        let image = RgbaImage {
            data: vec![0; 3147 * RGBA],
            has_alpha: false,
            height: 3147,
            interpolate: false,
            mask_alpha: false,
            width: 1,
        };
        let fitted = grid_fit(Transform { a: 0.5, b: 0.0, c: 0.0, d: 1573.5, e: 0.0, f: 0.0 }, 1, 3147, false).unwrap();
        let placed = place_image(&image, fitted).unwrap();
        assert_eq!(placed.pixmap.height(), 1574);
    }

    #[test]
    fn test_downscale_weights_color_by_alpha_unless_masked() {
        // An opaque red pixel beside a clear white one averages to half
        // covered red; the clear pixel's color must not bleed in.
        let mut image = RgbaImage {
            data: vec![255, 0, 0, 255, 255, 255, 255, 0],
            has_alpha: true,
            height: 1,
            interpolate: false,
            mask_alpha: false,
            width: 2,
        };
        assert_eq!(downscale(&image, 1, 1), [128, 0, 0, 128]);
        // With a mask's alpha, the colors average to pink, then half cover.
        image.mask_alpha = true;
        assert_eq!(downscale(&image, 1, 1), [128, 64, 64, 128]);
    }

    #[test]
    fn test_downscale_averages_opaque_colors_plainly() {
        let image = RgbaImage {
            data: vec![10, 0, 200, 255, 21, 255, 100, 255],
            has_alpha: false,
            height: 1,
            interpolate: false,
            mask_alpha: false,
            width: 2,
        };
        assert_eq!(downscale(&image, 1, 1), [16, 128, 150, 255]);
    }

    #[test]
    fn test_grid_fit_widens_an_image_a_rounding_error_short() {
        // A start of 119.99999, as float math puts 57.6 points at 150 dpi,
        // moves back to 119, and the image widens to 977 pixels.
        assert_eq!(fit_axis(119.999_99, 976.0), (119.0, 977.0));
        assert_eq!(fit_axis(120.0, 976.0), (120.0, 976.0));
        // An end within the tolerance past a boundary stays on it.
        assert_eq!(fit_axis(120.0, 976.000_9), (120.0, 976.0));
        assert_eq!(fit_axis(120.0, 976.001_2), (120.0, 977.0));
        // A full-page scan whose first row starts a rounding error above
        // the page, as float math puts 792 points at 150 dpi, keeps its
        // 1650 rows.
        assert_eq!(fit_axis(-0.000_12, 1650.0), (0.0, 1650.0));
        // Drawn upward from a start half a pixel down: out a pixel each way.
        assert_eq!(fit_axis(1647.5, -1400.0), (1648.0, -1401.0));
    }

    #[test]
    fn test_downscale_weighs_nearest_pixels_most() {
        // Three pixels into two: each target takes its
        // nearest pixel by 0.65 and the middle one by 0.35, where an area
        // average would give 30 and 150.
        let gray = |value: u8| [value, value, value, u8::MAX];
        let image = RgbaImage {
            data: [gray(0), gray(90), gray(180)].concat(),
            has_alpha: false,
            height: 1,
            interpolate: false,
            mask_alpha: false,
            width: 3,
        };
        assert_eq!(downscale(&image, 2, 1), [gray(32), gray(148)].concat());
    }

    #[test]
    fn test_stroke_outline_survives_a_cusp_kurbo_offsets_to_nan() {
        // A `y` curve doubling back on itself, from a real document.
        let mut path = BezPath::new();
        path.move_to((182.7869, 299.702));
        path.curve_to((183.115, 299.2177), (182.7869, 298.9833), (182.7869, 298.9833));
        let style = Stroke::new(32.0).with_caps(Cap::Round).with_join(Join::Round);
        let outline = stroke_outline(&path, &style, VELLO_TOLERANCE);
        assert!(outline.is_finite());
        // Round caps a width across around the curve.
        let bounds = outline.bounding_box();
        assert!(bounds.width() > 31.0 && bounds.height() > 31.0, "{bounds:?}");
    }

    #[test]
    fn test_closed_line_strokes_once_with_its_joins_as_caps() {
        let line = |close: bool| {
            let mut path = BezPath::new();
            path.move_to((0.0, 0.0));
            path.line_to((10.0, 0.0));
            if close {
                path.close_path();
            }
            path
        };
        let area = |path: &BezPath, style: &Stroke| stroke_outline(path, style, VELLO_TOLERANCE).area().abs();
        for (join, cap) in [(Join::Round, Cap::Round), (Join::Miter, Cap::Butt), (Join::Bevel, Cap::Butt)] {
            let closed = area(&line(true), &Stroke::new(2.0).with_join(join));
            let open = area(&line(false), &Stroke::new(2.0).with_caps(cap));
            assert!((closed - open).abs() < 0.1, "{join:?}: {closed} against {open}");
        }
    }
}
