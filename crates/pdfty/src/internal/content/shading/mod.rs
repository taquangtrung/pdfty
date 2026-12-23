//! Shadings: smooth color gradients, for `sh` and shading patterns.
//!
//! Axial (type 2) and radial (type 3) shadings are read into color stops
//! sampled from their function, which a rasterizer draws as a linear or
//! two-point radial gradient. Function-based and mesh shadings (types 1
//! and 4 to 7) are read into triangles with a color at each corner, or,
//! for a free-form or lattice mesh colored by a function, an offset into
//! stops sampled from it.

mod mesh;

use crate::internal::core::error::Result;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object};

use crate::internal::content::color::{ColorSpace, Plane, Rgba, SpotInks};
use crate::internal::content::function::Function;
use crate::internal::content::interp::Path;
use crate::internal::content::ops::{Point, Rectangle};
use crate::internal::content::shading::mesh::{
    COONS, Coloring, FREE_FORM, FUNCTION_BASED, LATTICE, MeshShading, TENSOR,
};

// ========================================================================
// Constants
// ========================================================================

const AXIAL: i64 = 2;
const RADIAL: i64 = 3;

/// Steps between the color stops sampled along a shading's domain: 256
/// stops in a table, the i-th at i/255 of the way.
const STOP_COUNT: u16 = 255;

// ========================================================================
// Data Structures
// ========================================================================

/// A gradient ready to draw.
#[derive(Clone, Debug)]
pub struct Shading {
    /// The color a shading pattern fills its area with first, if given.
    pub background: Option<Rgba>,
    /// The box, in shading space, the shading is clipped to, if given.
    pub bbox: Option<Rectangle>,
    /// Whether the color continues past each end.
    pub extend: [bool; 2],
    /// Where the gradient runs, in shading space.
    pub geometry: ShadingGeometry,
    /// Colors along the gradient, offsets from 0 to 1.
    pub stops: Vec<ColorStop>,
}

/// The shape of a gradient.
#[derive(Clone, Debug)]
pub enum ShadingGeometry {
    /// Color varies along the line from `start` to `end`.
    Axial(Axial),
    /// Triangles whose color is blended from their corners; the shading
    /// paints only inside them.
    Mesh(Vec<[MeshVertex; 3]>),
    /// Triangles whose corners carry an offset into the stops: a point's
    /// color is the stops' at the blend of its corners' offsets, as a
    /// mesh colored by a function of one parameter draws. The shading
    /// paints only inside them.
    OffsetMesh(Vec<[OffsetVertex; 3]>),
    /// Color varies between two circles.
    Radial(Radial),
}

/// A corner of a mesh triangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshVertex {
    /// The color there, opaque.
    pub color: Rgba,
    /// Where, in shading space.
    pub point: Point,
}

/// A corner of a triangle in an offset mesh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OffsetVertex {
    /// From 0 at the first stop to 1 at the last.
    pub offset: f32,
    /// Where, in shading space.
    pub point: Point,
}

/// The axis of an axial shading.
#[derive(Clone, Copy, Debug)]
pub struct Axial {
    /// Where offset 1 lies.
    pub end: Point,
    /// Where offset 0 lies.
    pub start: Point,
}

/// The circles of a radial shading.
#[derive(Clone, Copy, Debug)]
pub struct Radial {
    /// The center of the circle at offset 1.
    pub end: Point,
    /// The radius of the circle at offset 1.
    pub end_radius: f32,
    /// The center of the circle at offset 0.
    pub start: Point,
    /// The radius of the circle at offset 0.
    pub start_radius: f32,
}

/// A color at an offset along a gradient.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorStop {
    /// The color, opaque.
    pub color: Rgba,
    /// From 0 at the start to 1 at the end.
    pub offset: f32,
}

// ========================================================================
// Shading
// ========================================================================

impl Shading {
    /// The shading `object` describes, or `None` if it is a kind not drawn
    /// yet or cannot be read.
    /// Roughly how many bytes the shading holds.
    pub(crate) fn approximate_bytes(&self) -> usize {
        let triangles = match &self.geometry {
            ShadingGeometry::Mesh(triangles) => size_of_val(triangles.as_slice()),
            ShadingGeometry::OffsetMesh(triangles) => size_of_val(triangles.as_slice()),
            ShadingGeometry::Axial(_) | ShadingGeometry::Radial(_) => 0,
        };
        size_of::<Self>() + size_of_val(self.stops.as_slice()) + triangles
    }

    /// The shading as drawn on `plane`: its colors, already RGB, are
    /// taken back to CMYK, so a CMYK gradient's black may move to the
    /// other inks.
    #[must_use]
    pub(crate) fn on_plane(mut self, plane: Plane) -> Self {
        let map = |color: &mut Rgba| {
            let [r, g, b] = plane.rgb([color.r, color.g, color.b]);
            *color = Rgba { a: color.a, b, g, r };
        };
        if let Some(background) = &mut self.background {
            map(background);
        }
        self.stops.iter_mut().for_each(|stop| map(&mut stop.color));
        if let ShadingGeometry::Mesh(triangles) = &mut self.geometry {
            triangles.iter_mut().flatten().for_each(|vertex| map(&mut vertex.color));
        }
        self
    }

    /// The shading `object` gives, on a page with spot `inks`.
    pub(crate) fn read(store: &Store, object: &Object, inks: &SpotInks) -> Result<Option<Self>> {
        let object = store.resolve(object)?;
        let dict = match &*object {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Integer(_)
            | Object::Name(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::String(_) => return Ok(None),
        };
        let numbers = |key: &[u8]| -> Result<Option<Vec<f32>>> {
            #[expect(clippy::cast_possible_truncation, reason = "geometry is f32")]
            let read = |value: &Object| -> Option<Vec<f32>> {
                value.as_array().ok()?.iter().map(|item| item.as_number().ok().map(|value| value as f32)).collect()
            };
            Ok(store.get_key(dict, key)?.and_then(|value| read(&value)))
        };
        let kind = store.get_key(dict, b"ShadingType")?.and_then(|kind| kind.as_integer().ok());
        if let Some(kind @ (FUNCTION_BASED | FREE_FORM | LATTICE | COONS | TENSOR)) = kind {
            let function = read_functions(store, store.get_key(dict, b"Function")?.as_deref())?;
            let Some(space) = store.get_key(dict, b"ColorSpace")? else { return Ok(None) };
            // Spot inks mix only through a function's table; a shading's
            // mesh corners' own colors convert as the space says.
            let space = match function {
                Some(_) => ColorSpace::from_object_on_page(store, &space, inks)?,
                None => ColorSpace::from_object(store, &space)?,
            };
            let Some(space) = space else { return Ok(None) };
            let coloring = Coloring { function: function.as_ref(), space: &space };
            let MeshShading { geometry, stops } = match &*object {
                Object::Stream(stream) if kind != FUNCTION_BASED => mesh::read_mesh(store, kind, stream, &coloring)?,
                _ => MeshShading {
                    geometry: ShadingGeometry::Mesh(mesh::sample_function(store, dict, &coloring)?),
                    stops: Vec::new(),
                },
            };
            let background = read_background(store, dict, &space)?;
            let bbox = read_bbox(numbers(b"BBox")?.as_deref());
            return Ok(Some(Self { background, bbox, extend: [false, false], geometry, stops }));
        }
        let coords = numbers(b"Coords")?.unwrap_or_default();
        let geometry = match (kind, coords.as_slice()) {
            (Some(AXIAL), &[x0, y0, x1, y1]) => {
                ShadingGeometry::Axial(Axial { end: Point { x: x1, y: y1 }, start: Point { x: x0, y: y0 } })
            }
            (Some(RADIAL), &[x0, y0, r0, x1, y1, r1]) => ShadingGeometry::Radial(Radial {
                end: Point { x: x1, y: y1 },
                end_radius: r1.max(0.0),
                start: Point { x: x0, y: y0 },
                start_radius: r0.max(0.0),
            }),
            (Some(_) | None, _) => return Ok(None),
        };
        let Some(space) = store.get_key(dict, b"ColorSpace")? else { return Ok(None) };
        let Some(space) = ColorSpace::from_object_on_page(store, &space, inks)? else { return Ok(None) };
        let Some(function) = read_functions(store, store.get_key(dict, b"Function")?.as_deref())? else {
            return Ok(None);
        };
        let domain = numbers(b"Domain")?.filter(|domain| domain.len() >= 2).unwrap_or_else(|| vec![0.0, 1.0]);
        let extend = match store.get_key(dict, b"Extend")?.as_deref().and_then(|extend| extend.as_array().ok()) {
            Some([Object::Boolean(start), Object::Boolean(end)]) => [*start, *end],
            Some(_) | None => [false, false],
        };
        let stops = sample_stops([domain[0], domain[1]], |t| {
            let [r, g, b] = space.to_rgb(&function.evaluate(&[t]));
            Rgba { a: 1.0, b, g, r }
        });
        let background = read_background(store, dict, &space)?;
        let bbox = read_bbox(numbers(b"BBox")?.as_deref());
        Ok(Some(Self { background, bbox, extend, geometry, stops }))
    }

    /// The area an axial shading paints, in shading space, where an end
    /// that does not extend stops it; `None` where it paints everywhere,
    /// and for the other kinds, whose areas are found pixel by pixel.
    /// `far` is how far from the axis's start, in shading space, the area
    /// must reach: past every point it is drawn over. Shading space has no
    /// usual scale, as a slide's may count 12,700 units to the point, so the
    /// caller finds it from what it draws on.
    #[must_use]
    pub fn coverage(&self, far: f32) -> Option<Path> {
        match &self.geometry {
            ShadingGeometry::Axial(axial) => {
                if self.extend == [true, true] {
                    return None;
                }
                let axis = Point { x: axial.end.x - axial.start.x, y: axial.end.y - axial.start.y };
                let length = axis.x.hypot(axis.y);
                if length == 0.0 {
                    return None;
                }
                let along = |t: f32| Point { x: axial.start.x + axis.x * t, y: axial.start.y + axis.y * t };
                let across = Point { x: -axis.y / length * far, y: axis.x / length * far };
                let reach = far / length;
                let (from, to) =
                    (if self.extend[0] { -reach } else { 0.0 }, if self.extend[1] { 1.0 + reach } else { 1.0 });
                let (a, b) = (along(from), along(to));
                let mut path = Path::default();
                path.move_to(Point { x: a.x + across.x, y: a.y + across.y });
                path.line_to(Point { x: b.x + across.x, y: b.y + across.y });
                path.line_to(Point { x: b.x - across.x, y: b.y - across.y });
                path.line_to(Point { x: a.x - across.x, y: a.y - across.y });
                path.close();
                Some(path)
            }
            // Only the outer end circle bounds a radial shading here.
            ShadingGeometry::Mesh(_) | ShadingGeometry::OffsetMesh(_) | ShadingGeometry::Radial(_) => None,
        }
    }
}

/// `/Function`: one function, or an array of one-output functions whose
/// outputs are joined.
fn read_functions(store: &Store, object: Option<&Object>) -> Result<Option<Function>> {
    let Some(object) = object else { return Ok(None) };
    match object.as_array() {
        Ok(list) => {
            let mut functions = Vec::new();
            for item in list {
                let Some(function) = Function::read(store, item)? else { return Ok(None) };
                functions.push(Function::clone(&function));
            }
            Ok(Some(Function::Joined(functions)))
        }
        Err(_) => Ok(Function::read(store, object)?.map(|function| Function::clone(&function))),
    }
}

/// `/BBox`: two corners, in either order.
fn read_bbox(numbers: Option<&[f32]>) -> Option<Rectangle> {
    let &[x0, y0, x1, y1] = numbers? else { return None };
    Some(Rectangle { height: (y1 - y0).abs(), width: (x1 - x0).abs(), x: x0.min(x1), y: y0.min(y1) })
}

/// `/Background` in the shading's color space.
/// [`STOP_COUNT`] + 1 stops evenly along `range`, colored by `color` of
/// the value there.
pub(super) fn sample_stops(range: [f32; 2], color: impl Fn(f32) -> Rgba) -> Vec<ColorStop> {
    (0..=STOP_COUNT)
        .map(|index| {
            let offset = f32::from(index) / f32::from(STOP_COUNT);
            ColorStop { color: color(range[0] + offset * (range[1] - range[0])), offset }
        })
        .collect()
}

fn read_background(store: &Store, dict: &Dictionary, space: &ColorSpace) -> Result<Option<Rgba>> {
    #[expect(clippy::cast_possible_truncation, reason = "color components are f32")]
    let components = store.get_key(dict, b"Background")?.and_then(|value| {
        value
            .as_array()
            .ok()?
            .iter()
            .map(|item| item.as_number().ok().map(|value| value as f32))
            .collect::<Option<Vec<_>>>()
    });
    Ok(components.map(|components| {
        let [r, g, b] = space.to_rgb(&components);
        Rgba { a: 1.0, b, g, r }
    }))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use crate::internal::core::syntax::{Dictionary, Name};

    use super::*;

    fn numbers(values: &[i64]) -> Object {
        Object::Array(values.iter().map(|&value| Object::Integer(value)).collect())
    }

    #[test]
    fn test_axial_stops_run_the_domain_through_the_function() {
        let store = Store::new(Limits::default());
        let function: Dictionary = [
            (Name::from(b"FunctionType"), Object::Integer(2)),
            (Name::from(b"C0"), numbers(&[1, 0, 0])),
            (Name::from(b"C1"), numbers(&[0, 0, 1])),
            (Name::from(b"N"), Object::Integer(1)),
            // The shading's domain reaches past the function's, which clips.
            (Name::from(b"Domain"), numbers(&[0, 1])),
        ]
        .into_iter()
        .collect();
        let shading: Dictionary = [
            (Name::from(b"ShadingType"), Object::Integer(2)),
            (Name::from(b"ColorSpace"), Object::Name(Name::from(b"DeviceRGB"))),
            (Name::from(b"Coords"), numbers(&[0, 0, 100, 0])),
            (Name::from(b"Domain"), numbers(&[0, 2])),
            (Name::from(b"Function"), Object::Dictionary(function)),
        ]
        .into_iter()
        .collect();
        let shading = Shading::read(&store, &Object::Dictionary(shading), &SpotInks::new()).unwrap().unwrap();
        let first = shading.stops.first().unwrap().color;
        let middle = shading.stops[usize::from(STOP_COUNT.div_ceil(2))].color;
        let last = shading.stops.last().unwrap().color;
        assert_eq!((first.r, first.b), (1.0, 0.0));
        assert_eq!((middle.r, middle.b), (0.0, 1.0));
        assert_eq!((last.r, last.b), (0.0, 1.0));
        assert_eq!(shading.extend, [false, false]);
    }
}
