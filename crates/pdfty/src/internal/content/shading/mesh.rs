//! Function-based and mesh shadings (types 1 and 4 to 7), read into
//! triangles with a color at each corner, or an offset into stops for a
//! free-form or lattice mesh colored by a function.
//!
//! A rasterizer fills each triangle by interpolating its corner colors, or
//! offsets, which then pick a stop.
//! Patches are evaluated on a grid; a function-based shading is sampled on
//! a grid over its domain. Colors are found at the grid's points, so a
//! function or color space that is not linear is followed closely, not
//! exactly.

use crate::internal::core::error::Result;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Stream};

use crate::internal::content::color::{ColorSpace, Rgba};
use crate::internal::content::function::Function;
use crate::internal::content::interp::read_transform;
use crate::internal::content::ops::{Point, Transform};
use crate::internal::content::shading::{ColorStop, MeshVertex, OffsetVertex, ShadingGeometry, sample_stops};
use crate::internal::content::stream::decode_stream;

// ========================================================================
// Constants
// ========================================================================

/// The shading types read here.
pub(super) const FUNCTION_BASED: i64 = 1;
pub(super) const FREE_FORM: i64 = 4;
pub(super) const LATTICE: i64 = 5;
pub(super) const COONS: i64 = 6;
pub(super) const TENSOR: i64 = 7;

/// How many cells a side a function-based shading is sampled on.
const FUNCTION_GRID: u16 = 64;

/// How many cells a side each patch is cut into, at most: MuPDF's eight,
/// which shows where a patch folds over itself.
const PATCH_STEPS: u16 = 8;

const BITS_PER_BYTE: usize = 8;

/// Where each of a patch's 12 boundary points sits in its 4 by 4 grid, in
/// stream order: counterclockwise from the corner at (0, 0).
const BOUNDARY: [(usize, usize); 12] =
    [(0, 0), (0, 1), (0, 2), (0, 3), (1, 3), (2, 3), (3, 3), (3, 2), (3, 1), (3, 0), (2, 0), (1, 0)];

/// Where a tensor patch's 4 inner points sit, in stream order.
const INTERIOR: [(usize, usize); 4] = [(1, 1), (1, 2), (2, 2), (2, 1)];

// ========================================================================
// Data Structures
// ========================================================================

/// How corner colors become RGB: through the shading's function if it has
/// one, then its color space.
pub(super) struct Coloring<'a> {
    pub(super) function: Option<&'a Function>,
    pub(super) space: &'a ColorSpace,
}

/// A mesh shading as read: its triangles and, for corners that carry an
/// offset, the stops it indexes.
pub(super) struct MeshShading {
    pub(super) geometry: ShadingGeometry,
    pub(super) stops: Vec<ColorStop>,
}

/// Reads the bits of a mesh's stream, most significant first.
struct BitReader<'a> {
    data: &'a [u8],
    /// In bits.
    position: usize,
}

/// How a mesh's stream lays out each vertex.
struct Layout {
    bits_per_component: u8,
    bits_per_coordinate: u8,
    bits_per_flag: u8,
    /// The `/Decode` ranges: x, y, then each color component.
    decode: Vec<[f32; 2]>,
}

/// A patch as read: its 4 by 4 control points and its corner colors in
/// the order the stream gives them, at (0, 0), (0, 3), (3, 3) and (3, 0).
struct Patch {
    colors: [Vec<f32>; 4],
    points: [[Point; 4]; 4],
}

// ========================================================================
// Reading
// ========================================================================

/// Samples a type 1 shading: `/Function` of two inputs over `/Domain`,
/// placed by `/Matrix`.
pub(super) fn sample_function(
    store: &Store,
    dict: &Dictionary,
    coloring: &Coloring<'_>,
) -> Result<Vec<[MeshVertex; 3]>> {
    let Some(function) = coloring.function else { return Ok(Vec::new()) };
    let domain = match numbers(store, dict, b"Domain")?.as_deref() {
        Some(&[x0, x1, y0, y1, ..]) => [x0, x1, y0, y1],
        Some(_) | None => [0.0, 1.0, 0.0, 1.0],
    };
    let matrix = match store.get_key(dict, b"Matrix")? {
        Some(matrix) => read_transform(&matrix).unwrap_or(Transform::IDENTITY),
        None => Transform::IDENTITY,
    };
    let steps = usize::from(FUNCTION_GRID) + 1;
    let mut grid = Vec::with_capacity(steps * steps);
    for row in 0..=FUNCTION_GRID {
        let y = domain[2] + (domain[3] - domain[2]) * f32::from(row) / f32::from(FUNCTION_GRID);
        for column in 0..=FUNCTION_GRID {
            let x = domain[0] + (domain[1] - domain[0]) * f32::from(column) / f32::from(FUNCTION_GRID);
            let color = rgba(coloring.space.to_rgb(&function.evaluate(&[x, y])));
            grid.push(MeshVertex { color, point: matrix.apply(Point { x, y }) });
        }
    }
    Ok(lattice_triangles(&grid, steps))
}

/// Reads a mesh shading's stream into triangles.
pub(super) fn read_mesh(store: &Store, kind: i64, stream: &Stream, coloring: &Coloring<'_>) -> Result<MeshShading> {
    let dict = &stream.dict;
    let bits = |key: &[u8]| -> Result<u8> {
        let value = store.get_key(dict, key)?.and_then(|value| value.as_integer().ok());
        Ok(value.and_then(|value| u8::try_from(value).ok()).filter(|&value| (1..=32).contains(&value)).unwrap_or(0))
    };
    let components = if coloring.function.is_some() { 1 } else { coloring.space.components() };
    let decode = numbers(store, dict, b"Decode")?.unwrap_or_default();
    let decode: Vec<[f32; 2]> = decode.as_chunks::<2>().0.to_vec();
    let layout = Layout {
        bits_per_component: bits(b"BitsPerComponent")?,
        bits_per_coordinate: bits(b"BitsPerCoordinate")?,
        bits_per_flag: if kind == LATTICE { 0 } else { bits(b"BitsPerFlag")? },
        decode,
    };
    let empty = MeshShading { geometry: ShadingGeometry::Mesh(Vec::new()), stops: Vec::new() };
    if layout.bits_per_component == 0 || layout.bits_per_coordinate == 0 || layout.decode.len() < 2 + components {
        return Ok(empty);
    }
    let data = decode_stream(store, stream)?;
    let mut reader = BitReader { data: &data, position: 0 };
    let per_row = store.get_key(dict, b"VerticesPerRow")?.and_then(|value| value.as_integer().ok());
    let per_row = per_row.and_then(|value| usize::try_from(value).ok()).filter(|&value| value >= 2);
    // With a function, color follows the parameter, not a blend of the
    // corners' colors: corners keep the parameter's offset along its range,
    // and stops sampled from the function color each point's blend of them.
    let range = layout.decode[2];
    let span = range[1] - range[0];
    let parametric = |reader: &mut BitReader<'_>| {
        let point = layout.read_point(reader)?;
        let value = Layout::read_value(reader, layout.bits_per_component, range)?;
        let offset = if span == 0.0 { 0.0 } else { (value - range[0]) / span };
        Some(OffsetVertex { offset, point })
    };
    let colored = |reader: &mut BitReader<'_>| layout.read_vertex(reader, coloring);
    let flags = layout.bits_per_flag;
    let cap = usize::try_from(store.limits().max_shading_triangles).unwrap_or(usize::MAX);
    let offsets = |triangles| MeshShading {
        geometry: ShadingGeometry::OffsetMesh(triangles),
        stops: sample_stops(range, |value| coloring.rgba(&[value])),
    };
    let colors = |triangles| MeshShading { geometry: ShadingGeometry::Mesh(triangles), stops: Vec::new() };
    Ok(match (kind, coloring.function, per_row) {
        (FREE_FORM, Some(_), _) => offsets(free_form(&mut reader, flags, cap, parametric)),
        (FREE_FORM, None, _) => colors(free_form(&mut reader, flags, cap, colored)),
        (LATTICE, Some(_), Some(per_row)) => offsets(lattice(&mut reader, per_row, cap, parametric)),
        (LATTICE, None, Some(per_row)) => colors(lattice(&mut reader, per_row, cap, colored)),
        (COONS | TENSOR, _, _) => colors(patches(&mut reader, &layout, coloring, kind == TENSOR, cap)),
        _ => empty,
    })
}

/// Type 4: each vertex's flag starts a triangle (0) or makes one with the
/// last triangle's second and third vertices (1) or first and third (2);
/// at most `cap` triangles.
fn free_form<V: Copy>(
    reader: &mut BitReader<'_>,
    bits_per_flag: u8,
    cap: usize,
    mut read_vertex: impl FnMut(&mut BitReader<'_>) -> Option<V>,
) -> Vec<[V; 3]> {
    let mut triangles = Vec::new();
    let mut fresh: Vec<V> = Vec::with_capacity(3);
    let mut last: Option<[V; 3]> = None;
    while triangles.len() < cap {
        let Some(flag) = reader.read(bits_per_flag) else { break };
        let Some(vertex) = read_vertex(reader) else { break };
        reader.align();
        // The two vertices after a 0 flag finish its triangle, whatever
        // their own flags say.
        if flag == 0 || !fresh.is_empty() {
            fresh.push(vertex);
            if let Ok(triangle) = <[V; 3]>::try_from(fresh.as_slice()) {
                fresh.clear();
                triangles.push(triangle);
                last = Some(triangle);
            }
            continue;
        }
        let triangle = match (flag, last) {
            (1, Some([_, b, c])) => [b, c, vertex],
            (2, Some([a, _, c])) => [a, c, vertex],
            _ => continue,
        };
        triangles.push(triangle);
        last = Some(triangle);
    }
    triangles
}

/// Type 5: rows of `per_row` vertices, each pair of rows a strip of
/// quadrilaterals; about `cap` triangles at most.
fn lattice<V: Copy>(
    reader: &mut BitReader<'_>,
    per_row: usize,
    cap: usize,
    mut read_vertex: impl FnMut(&mut BitReader<'_>) -> Option<V>,
) -> Vec<[V; 3]> {
    let mut vertices = Vec::new();
    while vertices.len() / 2 < cap {
        let Some(vertex) = read_vertex(reader) else { break };
        reader.align();
        vertices.push(vertex);
    }
    vertices.truncate(vertices.len() - vertices.len() % per_row);
    lattice_triangles(&vertices, per_row)
}

/// Types 6 and 7: Coons and tensor-product patches, cut into about `cap`
/// triangles at most. A flag of 1 to 3 shares the previous patch's second,
/// third or fourth edge.
fn patches(
    reader: &mut BitReader<'_>,
    layout: &Layout,
    coloring: &Coloring<'_>,
    tensor: bool,
    cap: usize,
) -> Vec<[MeshVertex; 3]> {
    let mut read = Vec::new();
    while let Some(flag) = reader.read(layout.bits_per_flag) {
        let Some(patch) = read_patch(reader, layout, read.last(), flag, tensor) else { break };
        reader.align();
        read.push(patch);
        if read.len() * 2 >= cap {
            break;
        }
    }
    // Finer grids while the triangles fit.
    let fit = (cap / (2 * read.len().max(1))).isqrt();
    let steps = u16::try_from(fit).unwrap_or(PATCH_STEPS).clamp(1, PATCH_STEPS);
    let mut triangles = Vec::with_capacity(read.len() * 2 * usize::from(steps).pow(2));
    for patch in &read {
        patch.tessellate(steps, coloring, &mut triangles);
    }
    triangles
}

/// One patch, after its flag: the points and colors it does not share.
fn read_patch(
    reader: &mut BitReader<'_>,
    layout: &Layout,
    previous: Option<&Patch>,
    flag: u32,
    tensor: bool,
) -> Option<Patch> {
    let mut boundary = [Point { x: 0.0, y: 0.0 }; 12];
    let mut colors: [Vec<f32>; 4] = Default::default();
    let first_new = if flag == 0 {
        0
    } else {
        let previous = previous?;
        let edge = usize::try_from(flag).ok().filter(|&edge| edge <= 3)?;
        for (index, point) in boundary.iter_mut().take(4).enumerate() {
            let (row, column) = BOUNDARY[(3 * edge + index) % BOUNDARY.len()];
            *point = previous.points[row][column];
        }
        colors[0].clone_from(&previous.colors[edge]);
        colors[1].clone_from(&previous.colors[(edge + 1) % 4]);
        4
    };
    for point in &mut boundary[first_new..] {
        *point = layout.read_point(reader)?;
    }
    let mut points = [[Point { x: 0.0, y: 0.0 }; 4]; 4];
    for (point, &(row, column)) in boundary.iter().zip(&BOUNDARY) {
        points[row][column] = *point;
    }
    if tensor {
        for &(row, column) in &INTERIOR {
            points[row][column] = layout.read_point(reader)?;
        }
    } else {
        coons_interior(&mut points);
    }
    for color in &mut colors[if flag == 0 { 0 } else { 2 }..] {
        *color = layout.read_components(reader)?;
    }
    Some(Patch { colors, points })
}

/// The inner control points that make a tensor patch the same surface as
/// the Coons patch of its boundary.
fn coons_interior(p: &mut [[Point; 4]; 4]) {
    let inner = |corner: Point, near: [Point; 2], far: [Point; 2], side: [Point; 2], opposite: Point| Point {
        x: (-4.0 * corner.x + 6.0 * (near[0].x + near[1].x) - 2.0 * (far[0].x + far[1].x)
            + 3.0 * (side[0].x + side[1].x)
            - opposite.x)
            / 9.0,
        y: (-4.0 * corner.y + 6.0 * (near[0].y + near[1].y) - 2.0 * (far[0].y + far[1].y)
            + 3.0 * (side[0].y + side[1].y)
            - opposite.y)
            / 9.0,
    };
    p[1][1] = inner(p[0][0], [p[0][1], p[1][0]], [p[0][3], p[3][0]], [p[3][1], p[1][3]], p[3][3]);
    p[1][2] = inner(p[0][3], [p[0][2], p[1][3]], [p[0][0], p[3][3]], [p[3][2], p[1][0]], p[3][0]);
    p[2][1] = inner(p[3][0], [p[3][1], p[2][0]], [p[3][3], p[0][0]], [p[0][1], p[2][3]], p[0][3]);
    p[2][2] = inner(p[3][3], [p[3][2], p[2][3]], [p[3][0], p[0][3]], [p[0][2], p[2][0]], p[0][0]);
}

/// Two triangles for each cell of a grid of vertices `per_row` wide.
fn lattice_triangles<V: Copy>(vertices: &[V], per_row: usize) -> Vec<[V; 3]> {
    let rows: Vec<&[V]> = vertices.chunks_exact(per_row).collect();
    let mut triangles = Vec::with_capacity(rows.len().saturating_sub(1) * (per_row - 1) * 2);
    for pair in rows.windows(2) {
        for column in 0..per_row - 1 {
            let (a, b) = (pair[0][column], pair[0][column + 1]);
            let (c, d) = (pair[1][column], pair[1][column + 1]);
            triangles.push([a, b, c]);
            triangles.push([b, d, c]);
        }
    }
    triangles
}

/// `key` as an array of numbers.
fn numbers(store: &Store, dict: &Dictionary, key: &[u8]) -> Result<Option<Vec<f32>>> {
    let Some(value) = store.get_key(dict, key)? else { return Ok(None) };
    let Ok(items) = value.as_array() else { return Ok(None) };
    #[expect(clippy::cast_possible_truncation, reason = "geometry is f32")]
    Ok(items.iter().map(|item| item.as_number().ok().map(|value| value as f32)).collect())
}

fn rgba([r, g, b]: [f32; 3]) -> Rgba {
    Rgba { a: 1.0, b, g, r }
}

// ========================================================================
// Coloring
// ========================================================================

impl Coloring<'_> {
    fn rgba(&self, components: &[f32]) -> Rgba {
        rgba(match self.function {
            Some(function) => self.space.to_rgb(&function.evaluate(components)),
            None => self.space.to_rgb(components),
        })
    }
}

// ========================================================================
// BitReader
// ========================================================================

impl BitReader<'_> {
    /// The next `bits` bits, up to 32; `None` past the end. Zero bits read
    /// as 0.
    fn read(&mut self, bits: u8) -> Option<u32> {
        let bits = usize::from(bits);
        if self.position + bits > self.data.len() * BITS_PER_BYTE {
            return None;
        }
        let mut value = 0_u32;
        for _ in 0..bits {
            let byte = self.data[self.position / BITS_PER_BYTE];
            let bit = (byte >> (BITS_PER_BYTE - 1 - self.position % BITS_PER_BYTE)) & 1;
            value = (value << 1) | u32::from(bit);
            self.position += 1;
        }
        Some(value)
    }

    /// Skips to the next byte, where each vertex or patch starts.
    fn align(&mut self) {
        self.position = self.position.next_multiple_of(BITS_PER_BYTE);
    }
}

// ========================================================================
// Layout
// ========================================================================

impl Layout {
    /// `bits` read and mapped onto `range`.
    fn read_value(reader: &mut BitReader<'_>, bits: u8, range: [f32; 2]) -> Option<f32> {
        let raw = reader.read(bits)?;
        // `bits` is from 1 to 32: the layout refuses zero.
        let max = u32::MAX >> (u32::BITS - u32::from(bits));
        #[expect(clippy::cast_possible_truncation, reason = "shading values are f32")]
        let fraction = (f64::from(raw) / f64::from(max)) as f32;
        Some(range[0] + fraction * (range[1] - range[0]))
    }

    fn read_point(&self, reader: &mut BitReader<'_>) -> Option<Point> {
        let x = Self::read_value(reader, self.bits_per_coordinate, self.decode[0])?;
        let y = Self::read_value(reader, self.bits_per_coordinate, self.decode[1])?;
        Some(Point { x, y })
    }

    fn read_components(&self, reader: &mut BitReader<'_>) -> Option<Vec<f32>> {
        self.decode[2..].iter().map(|&range| Self::read_value(reader, self.bits_per_component, range)).collect()
    }

    fn read_vertex(&self, reader: &mut BitReader<'_>, coloring: &Coloring<'_>) -> Option<MeshVertex> {
        let point = self.read_point(reader)?;
        let color = coloring.rgba(&self.read_components(reader)?);
        Some(MeshVertex { color, point })
    }
}

// ========================================================================
// Patch
// ========================================================================

impl Patch {
    /// Cuts the patch into `steps` by `steps` cells of two triangles,
    /// with colors blended between the corners and then made RGB. Where
    /// the patch folds over itself, the later cells show: as MuPDF paints
    /// them, rows of rising v, each from u = 1 back to 0.
    fn tessellate(&self, steps: u16, coloring: &Coloring<'_>, triangles: &mut Vec<[MeshVertex; 3]>) {
        let side = usize::from(steps) + 1;
        let mut grid = Vec::with_capacity(side * side);
        let components = self.colors.iter().map(Vec::len).min().unwrap_or(0);
        let mut blended = vec![0.0; components];
        for row in 0..=steps {
            let v = f32::from(row) / f32::from(steps);
            for column in (0..=steps).rev() {
                let u = f32::from(column) / f32::from(steps);
                let weights = [(1.0 - u) * (1.0 - v), (1.0 - u) * v, u * v, u * (1.0 - v)];
                for (index, value) in blended.iter_mut().enumerate() {
                    *value = weights.iter().zip(&self.colors).map(|(weight, color)| weight * color[index]).sum();
                }
                grid.push(MeshVertex { color: coloring.rgba(&blended), point: self.point_at(u, v) });
            }
        }
        triangles.extend(lattice_triangles(&grid, side));
    }

    /// The surface's point at (`u`, `v`): the Bernstein-weighted sum of
    /// the control points.
    fn point_at(&self, u: f32, v: f32) -> Point {
        let bernstein = |t: f32| {
            let s = 1.0 - t;
            [s * s * s, 3.0 * t * s * s, 3.0 * t * t * s, t * t * t]
        };
        let (along_u, along_v) = (bernstein(u), bernstein(v));
        let mut point = Point { x: 0.0, y: 0.0 };
        for (row, weight_u) in self.points.iter().zip(along_u) {
            for (control, weight_v) in row.iter().zip(along_v) {
                point.x += control.x * weight_u * weight_v;
                point.y += control.y * weight_u * weight_v;
            }
        }
        point
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use crate::internal::core::syntax::{Name, Object};

    use super::*;

    #[test]
    fn test_free_form_flag_reuses_the_last_two_vertices() {
        let triangles = read_free_form(&Limits::default());
        let points: Vec<[(f32, f32); 3]> =
            triangles.iter().map(|triangle| triangle.map(|vertex| (vertex.point.x, vertex.point.y))).collect();
        assert_eq!(points, [[(0.0, 0.0), (10.0, 0.0), (0.0, 10.0)], [(10.0, 0.0), (0.0, 10.0), (10.0, 10.0)]]);
        assert_eq!(triangles[1][2].color, Rgba { a: 1.0, b: 1.0, g: 1.0, r: 1.0 });
    }

    #[test]
    fn test_free_form_stops_at_the_triangle_cap() {
        assert_eq!(read_free_form(&Limits::default().with_max_shading_triangles(1)).len(), 1);
    }

    /// Two triangles of a free-form mesh, read under `limits`.
    fn read_free_form(limits: &Limits) -> Vec<[MeshVertex; 3]> {
        let store = Store::new(limits.clone());
        let ranges = [0, 255, 0, 255, 0, 1, 0, 1, 0, 1].map(Object::Integer).to_vec();
        let dict = Dictionary::from_iter(
            [(&b"BitsPerCoordinate"[..], 8), (b"BitsPerComponent", 8), (b"BitsPerFlag", 8)]
                .map(|(key, bits)| (Name::from(key), Object::Integer(bits)))
                .into_iter()
                .chain([(Name::from(b"Decode"), Object::Array(ranges))]),
        );
        // Flag, x, y, r, g, b: a red, green, blue triangle, then a white
        // vertex that makes a second with the green and blue ones.
        let data = [[0, 0, 0, 255, 0, 0], [0, 10, 0, 0, 255, 0], [0, 0, 10, 0, 0, 255], [1, 10, 10, 255, 255, 255]];
        let stream = Stream::new(dict, data.concat());
        let coloring = Coloring { function: None, space: &ColorSpace::DeviceRgb };
        let MeshShading { geometry: ShadingGeometry::Mesh(triangles), .. } =
            read_mesh(&store, FREE_FORM, &stream, &coloring).unwrap()
        else {
            panic!("a mesh colored at its corners");
        };
        triangles
    }

    #[test]
    fn test_patch_paints_rows_of_rising_v_each_from_u_one_back() {
        // A unit square whose surface point at (u, v) is (u, v).
        #[expect(clippy::cast_precision_loss, reason = "small grid indices")]
        let points = std::array::from_fn(|u| std::array::from_fn(|v| Point { x: u as f32 / 3.0, y: v as f32 / 3.0 }));
        let patch = Patch { colors: std::array::from_fn(|_| vec![0.0]), points };
        let coloring = Coloring { function: None, space: &ColorSpace::DeviceGray };
        let mut triangles = Vec::new();
        patch.tessellate(2, &coloring, &mut triangles);
        // Overlapping folds show the higher v and the lower u: the first
        // row of cells runs along v = 0, from u = 1 back to 0.
        let first_row = &triangles[..4];
        assert!(first_row.iter().flatten().all(|vertex| vertex.point.y <= 0.5), "{first_row:?}");
        assert!(triangles[0].iter().all(|vertex| vertex.point.x >= 0.5), "{:?}", triangles[0]);
        assert!(triangles[3].iter().all(|vertex| vertex.point.x <= 0.5), "{:?}", triangles[3]);
    }

    #[test]
    fn test_coons_interior_of_a_square_is_its_grid() {
        // A boundary of straight sides through the points (i, j).
        let mut points = [[Point { x: 0.0, y: 0.0 }; 4]; 4];
        for &(row, column) in &BOUNDARY {
            #[expect(clippy::cast_precision_loss, reason = "small grid indices")]
            let point = Point { x: row as f32, y: column as f32 };
            points[row][column] = point;
        }
        coons_interior(&mut points);
        for &(row, column) in &INTERIOR {
            let point = points[row][column];
            #[expect(clippy::cast_precision_loss, reason = "small grid indices")]
            let expected = (row as f32, column as f32);
            assert!((point.x - expected.0).abs() < 1.0e-5 && (point.y - expected.1).abs() < 1.0e-5, "{point:?}");
        }
    }
}
