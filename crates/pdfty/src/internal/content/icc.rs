//! ICC profiles, read as conversions to sRGB.
//!
//! A profile maps its device colors to a connection space, XYZ or Lab
//! under the D50 illuminant, by a gray curve, by three curves and a
//! matrix, or by tables. This module evaluates that map and takes the
//! result to sRGB with the relative colorimetric intent and black point
//! compensation: the profile's white draws white and its darkest color
//! black. It is the intent a PDF has unless it names another; the others
//! are drawn as this one.
//!
//! The parts of a profile that only a printer or a proof needs are not
//! read: named colors, device links, absolute colors, and the
//! floating-point tables of version 4.3 (`D2Bx`), which come with the
//! tables read here.

use std::sync::LazyLock;

// ========================================================================
// Constants
// ========================================================================

/// The most components an ICCBased space may have, and so the most
/// channels a color has on its way through a profile.
const MAX_CHANNELS: usize = 4;

/// Where the header names the space of the profile's colors, and the
/// connection space.
const DEVICE_SPACE: usize = 16;
const CONNECTION_SPACE: usize = 20;
/// Where the header has the signature every profile carries.
const SIGNATURE: usize = 36;
/// Where the tag table starts, the size of one of its entries, and the
/// most entries looked at.
const TAG_TABLE: usize = 128;
const TAG_ENTRY: usize = 12;
const MAX_TAGS: usize = 256;

/// The length of a tag's type name and reserved bytes, where its data
/// starts.
const TYPE_HEADER: usize = 8;

/// Where an `mft1` or `mft2` table's own data starts: past the channel
/// counts, the grid size and a matrix that only an XYZ input uses.
const LUT_TABLES: usize = 48;
/// The entries in each curve of an `mft1` table.
const LUT8_ENTRIES: usize = 256;
/// Where an `mAB ` or `mBA ` tag's grid data starts, past the grid's sides
/// and its samples' size.
const GRID_HEADER: usize = 20;
/// Where that size is.
const GRID_PRECISION: usize = 16;

/// The parameters each function type of a `para` curve has.
const PARAMETER_COUNTS: [usize; 5] = [1, 3, 4, 5, 7];

/// The white of the connection space: D50.
const D50: [f32; 3] = [0.9642, 1.0, 0.8249];

/// The largest XYZ value an encoded sample stands for, a sample being a
/// fraction of 65535: 1 + 32767/32768.
const XYZ_SCALE: f32 = 65535.0 / 32768.0;
/// What a 16-bit Lab sample of a version 2 table is a fraction of, against
/// the 65535 of version 4: L* 100 is 0xFF00 there.
const LEGACY_LAB_SCALE: f32 = 65535.0 / 65280.0;
/// The span of a* and b*, and where it starts.
const LAB_SPAN: f32 = 255.0;
const LAB_START: f32 = -128.0;

/// From XYZ under D50 to linear sRGB, white to white.
const XYZ_TO_SRGB: [[f32; 3]; 3] = [
    [3.133_856, -1.616_866_7, -0.490_614_6],
    [-0.978_768_4, 1.916_141_5, 0.033_454],
    [0.071_945_3, -0.228_991_4, 1.405_242_7],
];

/// The sRGB transfer curve: linear below the threshold, then a power curve.
const SRGB_LINEAR_LIMIT: f32 = 0.003_130_8;
const SRGB_LINEAR_SCALE: f32 = 12.92;
const SRGB_GAMMA: f32 = 1.0 / 2.4;
const SRGB_OFFSET: f32 = 0.055;

/// The CIE constants for converting Lab to XYZ and back.
const LAB_EPSILON: f32 = 6.0 / 29.0;
const LAB_L_OFFSET: f32 = 16.0;
const LAB_L_SCALE: f32 = 116.0;
const LAB_A_SCALE: f32 = 500.0;
const LAB_B_SCALE: f32 = 200.0;

/// The lightest a profile's black is taken to be: past it, the darkest
/// color measured is no black.
const MAX_BLACK_LIGHTNESS: f32 = 50.0;

/// How far a profile's colors may lie from sRGB, of a full channel, and
/// how many steps a channel is checked at, for the profile to be sRGB in
/// all but rounding.
const SRGB_TOLERANCE: f32 = 1.5 / 255.0;
const SRGB_STEPS: u8 = 8;

/// The steps of the table that gives linear light its sRGB value, as a power
/// for each channel of each pixel is slow: so many that the curve's steepest
/// part moves a fifth of a level a step.
const ENCODED_STEPS: u16 = 1 << 14;

// ========================================================================
// Data Structures
// ========================================================================

/// A color between two steps of a profile: as many channels as the step
/// gives, the rest unused.
type Channels = [f32; MAX_CHANNELS];

/// Three rows of three factors, then what each row adds.
type Matrix = [f32; 12];

/// An ICC profile of a gray, RGB or CMYK device, as a conversion to sRGB.
#[derive(Clone, Debug, PartialEq)]
pub struct IccProfile {
    components: usize,
    model: Model,
    /// From XYZ to linear sRGB, the profile's black going to black.
    to_linear: Matrix,
}

/// A profile's conversion with the first curve of each channel, the only
/// step that takes one value, worked out for each byte.
pub struct ByteConversion<'a> {
    curves: Vec<[f32; 256]>,
    profile: &'a IccProfile,
    rest: Rest<'a>,
}

/// What follows the curves of a [`ByteConversion`].
enum Rest<'a> {
    /// All that follows, to linear sRGB.
    Matrix(Matrix),
    Table(TableRest<'a>),
    /// The whole conversion: the curves are none.
    Whole,
}

/// The rest of a [`Pipeline`].
struct TableRest<'a> {
    encoding: Encoding,
    stages: &'a [Stage],
}

/// How a profile maps its device colors to the connection space.
#[derive(Clone, Debug, PartialEq)]
enum Model {
    /// Gray through a curve: to a share of white, or of L* where the
    /// connection space is Lab.
    Gray(GrayModel),
    /// RGB through a curve each, then the XYZ of each primary.
    Matrix(MatrixModel),
    /// Any device through tables.
    Table(Pipeline),
}

#[derive(Clone, Debug, PartialEq)]
struct GrayModel {
    curve: Curve,
    is_lightness: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct MatrixModel {
    curves: [Curve; 3],
    /// The XYZ of full red, green and blue.
    primaries: [[f32; 3]; 3],
}

/// Tables a color goes through in turn.
#[derive(Clone, Debug, PartialEq)]
struct Pipeline {
    encoding: Encoding,
    stages: Vec<Stage>,
}

/// How a table's samples stand for colors of the connection space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Lab,
    /// Lab as 16-bit tables of version 2 have it.
    LegacyLab,
    Xyz,
}

#[derive(Clone, Debug, PartialEq)]
enum Stage {
    /// A curve for each channel.
    Curves(Vec<Curve>),
    Grid(Grid),
    Matrix(Matrix),
}

#[derive(Clone, Debug, PartialEq)]
enum Curve {
    Parametric(Parametric),
    /// Values at even steps, a straight line between them.
    Table(Vec<f32>),
}

/// A power curve with a straight foot: `(a x + b) ^ gamma + e` from `d` on,
/// and `c x + f` below it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Parametric {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
    gamma: f32,
}

/// Colors at the nodes of a grid with a side for each channel in, the
/// first channel's nodes farthest apart.
#[derive(Clone, Debug, PartialEq)]
struct Grid {
    nodes: Vec<Channels>,
    /// The nodes along each side, at least two.
    sides: Vec<usize>,
}

// ========================================================================
// IccProfile
// ========================================================================

impl IccProfile {
    /// Reads the profile in `data`, for colors of `components` channels.
    /// `None` if it is damaged, is of another kind of device, or has no
    /// conversion this module evaluates.
    pub fn read(data: &[u8], components: usize) -> Option<Self> {
        let expected: &[u8] = match components {
            1 => b"GRAY",
            3 => b"RGB ",
            4 => b"CMYK",
            _ => return None,
        };
        if data.get(SIGNATURE..SIGNATURE + 4)? != b"acsp" || data.get(DEVICE_SPACE..DEVICE_SPACE + 4)? != expected {
            return None;
        }
        let is_lab = match data.get(CONNECTION_SPACE..CONNECTION_SPACE + 4)? {
            b"Lab " => true,
            b"XYZ " => false,
            _ => return None,
        };
        // The relative colorimetric table, or the perceptual one every
        // profile with tables has.
        let table = [&b"A2B1"[..], b"A2B0"]
            .into_iter()
            .filter_map(|name| find_tag(data, name))
            .find_map(|tag| Pipeline::read(tag, components, 3, is_lab));
        let model = match table {
            Some(table) => Model::Table(table),
            None if components == 1 => {
                Model::Gray(GrayModel { curve: Curve::read(find_tag(data, b"kTRC")?)?.0, is_lightness: is_lab })
            }
            None if components == 3 && !is_lab => Model::Matrix(MatrixModel {
                curves: [
                    Curve::read(find_tag(data, b"rTRC")?)?.0,
                    Curve::read(find_tag(data, b"gTRC")?)?.0,
                    Curve::read(find_tag(data, b"bTRC")?)?.0,
                ],
                primaries: [
                    read_xyz(find_tag(data, b"rXYZ")?)?,
                    read_xyz(find_tag(data, b"gXYZ")?)?,
                    read_xyz(find_tag(data, b"bXYZ")?)?,
                ],
            }),
            None => return None,
        };
        let mut profile = Self { components, model, to_linear: [0.0; 12] };
        profile.to_linear = linear_matrix(profile.measure_black(data, is_lab));
        Some(profile)
    }

    /// How many components a color of the profile's device has.
    #[must_use]
    pub fn components(&self) -> usize {
        self.components
    }

    /// Whether the profile's colors are sRGB's own, or its grays, so that
    /// they need no conversion.
    #[must_use]
    pub fn is_srgb(&self) -> bool {
        let at = |step: u8| f32::from(step) / f32::from(SRGB_STEPS);
        let is_kept = |color: [f32; 3]| {
            let drawn = self.to_rgb(&color[..self.components]);
            color.iter().zip(drawn).all(|(kept, drawn)| (kept - drawn).abs() <= SRGB_TOLERANCE)
        };
        match self.components {
            1 => (0..=SRGB_STEPS).all(|step| is_kept([at(step); 3])),
            3 => (0..=SRGB_STEPS).all(|red| {
                (0..=SRGB_STEPS).all(|green| (0..=SRGB_STEPS).all(|blue| is_kept([at(red), at(green), at(blue)])))
            }),
            _ => false,
        }
    }

    /// The device color `components`, each from 0 to 1, as sRGB. Missing
    /// components read as 0.
    #[must_use]
    pub fn to_rgb(&self, components: &[f32]) -> [f32; 3] {
        let [x, y, z] = self.model.to_xyz(channels(components));
        rgb(apply_matrix(&self.to_linear, [x, y, z, 0.0])).map(encode_srgb)
    }

    /// The conversion of 8-bit colors, for the pixels of an image: a
    /// channel's bytes stand for the values across its range of `ranges`.
    #[must_use]
    pub fn for_bytes(&self, ranges: &[(f32, f32)]) -> ByteConversion<'_> {
        let sampled = |curve: Option<&Curve>, (low, high): (f32, f32)| {
            std::array::from_fn(|byte| {
                let value = (low + fraction(byte, usize::from(u8::MAX)) * (high - low)).clamp(0.0, 1.0);
                curve.map_or(value, |curve| curve.evaluate(value))
            })
        };
        let tabled =
            |curves: &[Curve]| curves.iter().zip(ranges).map(|(curve, &range)| sampled(Some(curve), range)).collect();
        let untouched = || ranges.iter().map(|&range| sampled(None, range)).collect();
        match &self.model {
            Model::Matrix(MatrixModel { curves, primaries }) => {
                // The primaries and then XYZ to linear sRGB, as one matrix.
                let mut matrix = self.to_linear;
                for (row, factors) in matrix[..9].as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let to_channel = &self.to_linear[row * 3..][..3];
                    *factors = primaries.map(|primary| dot(to_channel, primary));
                }
                ByteConversion { curves: tabled(curves), profile: self, rest: Rest::Matrix(matrix) }
            }
            Model::Table(Pipeline { encoding, stages }) => {
                let (curves, stages) = match stages.split_first() {
                    Some((Stage::Curves(curves), rest)) => (tabled(curves), rest),
                    Some((Stage::Grid(_) | Stage::Matrix(_), _)) | None => (untouched(), stages.as_slice()),
                };
                ByteConversion { curves, profile: self, rest: Rest::Table(TableRest { encoding: *encoding, stages }) }
            }
            Model::Gray(_) => ByteConversion { curves: untouched(), profile: self, rest: Rest::Whole },
        }
    }

    /// The XYZ of the darkest color the device makes, as a neutral. A
    /// press's is not all its inks at full, which it never prints, but the
    /// inks the profile's own perceptual table prints black with.
    fn measure_black(&self, data: &[u8], is_lab: bool) -> [f32; 3] {
        let darkest = if self.components == MAX_CHANNELS {
            let printed = find_tag(data, b"B2A0").and_then(|tag| Pipeline::read(tag, 3, MAX_CHANNELS, is_lab));
            printed.map_or([1.0; MAX_CHANNELS], |table| {
                let neutral = -LAB_START / LAB_SPAN;
                let black = match table.encoding {
                    Encoding::Lab => [0.0, neutral, neutral, 0.0],
                    Encoding::LegacyLab => [0.0, neutral / LEGACY_LAB_SCALE, neutral / LEGACY_LAB_SCALE, 0.0],
                    Encoding::Xyz => [0.0; MAX_CHANNELS],
                };
                table.evaluate(black)
            })
        } else {
            [0.0; MAX_CHANNELS]
        };
        let [_, luminance, _] = self.model.to_xyz(darkest);
        let lightness = LAB_L_SCALE * lab_curve(luminance) - LAB_L_OFFSET;
        lab_to_xyz([lightness.clamp(0.0, MAX_BLACK_LIGHTNESS), 0.0, 0.0])
    }
}

// ========================================================================
// ByteConversion
// ========================================================================

impl ByteConversion<'_> {
    /// The color `components` as [`IccProfile::to_rgb`] converts it.
    #[must_use]
    pub fn to_rgb(&self, components: &[u8]) -> [f32; 3] {
        let mut color = [0.0; MAX_CHANNELS];
        for ((channel, curve), &value) in color.iter_mut().zip(&self.curves).zip(components) {
            *channel = curve[usize::from(value)];
        }
        let linear = match &self.rest {
            Rest::Matrix(matrix) => apply_matrix(matrix, color),
            Rest::Table(TableRest { encoding, stages }) => {
                let [x, y, z] = encoding.to_xyz(rgb(run_stages(stages, color)));
                apply_matrix(&self.profile.to_linear, [x, y, z, 0.0])
            }
            Rest::Whole => return self.profile.to_rgb(&color),
        };
        rgb(linear).map(encode_srgb)
    }
}

// ========================================================================
// Model
// ========================================================================

impl Model {
    fn to_xyz(&self, color: Channels) -> [f32; 3] {
        match self {
            Self::Gray(GrayModel { curve, is_lightness }) => {
                let value = curve.evaluate(color[0]);
                if *is_lightness { lab_to_xyz([value * 100.0, 0.0, 0.0]) } else { D50.map(|white| white * value) }
            }
            Self::Matrix(MatrixModel { curves, primaries }) => {
                let mut xyz = [0.0; 3];
                for ((curve, primary), value) in curves.iter().zip(primaries).zip(color) {
                    let light = curve.evaluate(value);
                    for (sum, part) in xyz.iter_mut().zip(primary) {
                        *sum += light * part;
                    }
                }
                xyz
            }
            Self::Table(pipeline) => pipeline.encoding.to_xyz(rgb(pipeline.evaluate(color))),
        }
    }
}

impl Encoding {
    fn to_xyz(self, sample: [f32; 3]) -> [f32; 3] {
        let scale = match self {
            Self::Lab => 1.0,
            Self::LegacyLab => LEGACY_LAB_SCALE,
            Self::Xyz => return sample.map(|value| value * XYZ_SCALE),
        };
        let [l, a, b] = sample.map(|value| value * scale);
        lab_to_xyz([l * 100.0, a * LAB_SPAN + LAB_START, b * LAB_SPAN + LAB_START])
    }
}

// ========================================================================
// Pipeline
// ========================================================================

impl Pipeline {
    /// Reads an `A2Bx` or `B2Ax` tag that takes `inputs` channels to
    /// `outputs`.
    fn read(tag: &[u8], inputs: usize, outputs: usize, is_lab: bool) -> Option<Self> {
        let kind = tag.get(..4)?;
        if (usize::from(*tag.get(8)?), usize::from(*tag.get(9)?)) != (inputs, outputs) {
            return None;
        }
        let stages = match kind {
            b"mft1" | b"mft2" => read_lut(tag, inputs, outputs)?,
            b"mAB " => read_lut_stages(tag, inputs, outputs, false)?,
            b"mBA " => read_lut_stages(tag, inputs, outputs, true)?,
            _ => return None,
        };
        let encoding = match (is_lab, kind) {
            (false, _) => Encoding::Xyz,
            (true, b"mft2") => Encoding::LegacyLab,
            (true, _) => Encoding::Lab,
        };
        Some(Self { encoding, stages })
    }

    fn evaluate(&self, color: Channels) -> Channels {
        run_stages(&self.stages, color)
    }
}

fn run_stages(stages: &[Stage], color: Channels) -> Channels {
    stages.iter().fold(color, |color, stage| match stage {
        Stage::Curves(curves) => {
            let mut out = color;
            for (value, curve) in out.iter_mut().zip(curves) {
                *value = curve.evaluate(*value);
            }
            out
        }
        Stage::Grid(grid) => grid.evaluate(color),
        Stage::Matrix(matrix) => apply_matrix(matrix, color),
    })
}

/// The curves, grid and curves of an `mft1` or `mft2` tag.
fn read_lut(tag: &[u8], inputs: usize, outputs: usize) -> Option<Vec<Stage>> {
    let side = usize::from(*tag.get(10)?);
    let is_wide = tag.get(..4)? == b"mft2";
    let (width, input_entries, output_entries, tables) = if is_wide {
        (2, read_u16(tag, LUT_TABLES)?, read_u16(tag, LUT_TABLES + 2)?, LUT_TABLES + 4)
    } else {
        (1, LUT8_ENTRIES, LUT8_ENTRIES, LUT_TABLES)
    };
    let curves = |at: usize, count: usize, entries: usize| -> Option<Vec<Curve>> {
        (0..count)
            .map(|curve| Curve::from_samples(read_samples(tag, at + curve * entries * width, entries, width)?))
            .collect()
    };
    let grid_at = tables + inputs * input_entries * width;
    let grid = Grid::read(tag, grid_at, vec![side; inputs], outputs, width)?;
    let output_at = grid_at + grid.nodes.len() * outputs * width;
    Some(vec![
        Stage::Curves(curves(tables, inputs, input_entries)?),
        Stage::Grid(grid),
        Stage::Curves(curves(output_at, outputs, output_entries)?),
    ])
}

/// The stages of an `mAB ` tag, or of an `mBA ` one, `from_connection`,
/// which has them the other way around. A stage the tag has no offset for
/// is left out.
fn read_lut_stages(tag: &[u8], inputs: usize, outputs: usize, from_connection: bool) -> Option<Vec<Stage>> {
    let offset = |index: usize| -> Option<Option<usize>> {
        let at = read_u32(tag, 12 + index * 4)?;
        (at < tag.len()).then_some((at != 0).then_some(at))
    };
    let curves = |index: usize, count: usize| -> Option<Option<Stage>> {
        let Some(mut at) = offset(index)? else { return Some(None) };
        let mut curves = Vec::with_capacity(count);
        for _ in 0..count {
            let (curve, length) = Curve::read(tag.get(at..)?)?;
            curves.push(curve);
            at += length.next_multiple_of(4);
        }
        Some(Some(Stage::Curves(curves)))
    };
    let matrix = match offset(1)? {
        Some(at) => {
            let mut matrix = [0.0; 12];
            for (index, value) in matrix.iter_mut().enumerate() {
                *value = read_fixed(tag, at + index * 4)?;
            }
            Some(Stage::Matrix(matrix))
        }
        None => None,
    };
    let grid = match offset(3)? {
        Some(at) => {
            let sides = tag.get(at..at + inputs)?.iter().map(|&side| usize::from(side)).collect();
            let width = usize::from(*tag.get(at + GRID_PRECISION)?);
            Some(Stage::Grid(Grid::read(tag, at + GRID_HEADER, sides, outputs, width)?))
        }
        None => None,
    };
    // Without a grid, channels cannot change in number.
    if grid.is_none() && inputs != outputs {
        return None;
    }
    // The connection space's side has the B and M curves, the device's A.
    let (device, connection) = if from_connection { (outputs, inputs) } else { (inputs, outputs) };
    let mut stages = [curves(4, device)?, grid, curves(2, connection)?, matrix, curves(0, connection)?];
    if from_connection {
        stages.reverse();
    }
    Some(stages.into_iter().flatten().collect())
}

// ========================================================================
// Curve
// ========================================================================

impl Curve {
    /// Reads a `curv` or `para` element, and its length in bytes.
    #[expect(clippy::many_single_char_names, reason = "the parameters as the ICC names them")]
    fn read(element: &[u8]) -> Option<(Self, usize)> {
        match element.get(..4)? {
            b"curv" => {
                let count = read_u32(element, TYPE_HEADER)?;
                let at = TYPE_HEADER + 4;
                let curve = match count {
                    0 => Self::power(1.0),
                    1 => Self::power(read_u16(element, at).map(|gamma| fraction(gamma, 1 << 8))?),
                    _ => Self::from_samples(read_samples(element, at, count, 2)?)?,
                };
                Some((curve, at + count * 2))
            }
            b"para" => {
                let kind = read_u16(element, TYPE_HEADER)?;
                let count = *PARAMETER_COUNTS.get(kind)?;
                let at = TYPE_HEADER + 4;
                let mut values = [0.0; 7];
                for (index, value) in values[..count].iter_mut().enumerate() {
                    *value = read_fixed(element, at + index * 4)?;
                }
                let [gamma, a, b, c, d, e, f] = values;
                let foot = if a == 0.0 { 0.0 } else { -b / a };
                let curve = match kind {
                    0 => return Some((Self::power(gamma), at + count * 4)),
                    1 => Parametric { a, b, c: 0.0, d: foot, e: 0.0, f: 0.0, gamma },
                    // The third function's `c` is added on both sides.
                    2 => Parametric { a, b, c: 0.0, d: foot, e: c, f: c, gamma },
                    3 => Parametric { a, b, c, d, e: 0.0, f: 0.0, gamma },
                    _ => Parametric { a, b, c, d, e, f, gamma },
                };
                Some((Self::Parametric(curve), at + count * 4))
            }
            _ => None,
        }
    }

    fn power(gamma: f32) -> Self {
        Self::Parametric(Parametric { a: 1.0, b: 0.0, c: 0.0, d: 0.0, e: 0.0, f: 0.0, gamma })
    }

    /// A table curve, which needs two values to have a step.
    fn from_samples(samples: Vec<f32>) -> Option<Self> {
        (samples.len() >= 2).then_some(Self::Table(samples))
    }

    fn evaluate(&self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::Parametric(Parametric { a, b, c, d, e, f, gamma }) => {
                if x >= *d {
                    (a * x + b).max(0.0).powf(*gamma) + e
                } else {
                    c * x + f
                }
            }
            Self::Table(values) => {
                let (node, past) = split(x, values.len());
                values[node] + (values[node + 1] - values[node]) * past
            }
        }
    }
}

// ========================================================================
// Grid
// ========================================================================

impl Grid {
    /// Reads a grid's samples, `width` bytes each. `None` unless the data
    /// holds them all, which bounds the grid by the profile's size.
    fn read(tag: &[u8], at: usize, sides: Vec<usize>, outputs: usize, width: usize) -> Option<Self> {
        if sides.iter().any(|&side| side < 2) || !matches!(width, 1 | 2) {
            return None;
        }
        let count = sides.iter().try_fold(outputs, |count, &side| count.checked_mul(side))?;
        let values = read_samples(tag, at, count, width)?;
        let nodes = values.chunks_exact(outputs).map(channels).collect();
        Some(Self { nodes, sides })
    }

    /// The color between the nodes around `color`. Within a cell of three
    /// sides the color is read from the tetrahedron it lies in, which
    /// keeps grays gray; a fourth side, the first, is a straight line
    /// between two such cells.
    fn evaluate(&self, color: Channels) -> Channels {
        let mut base = 0;
        // How far past its node each channel is, and how many nodes on
        // the channel's next one is.
        let mut steps = [(0.0_f32, 0_usize); MAX_CHANNELS];
        let mut stride = 1;
        for ((step, value), &side) in steps.iter_mut().zip(color).zip(&self.sides).rev() {
            let (node, past) = split(value.clamp(0.0, 1.0), side);
            base += node * stride;
            *step = (past, stride);
            stride *= side;
        }
        let steps = &mut steps[..self.sides.len()];
        let (line, cell) = steps.split_at_mut(steps.len().saturating_sub(3));
        // The farthest past its node first.
        for (a, b) in [(0, 1), (1, 2), (0, 1)] {
            if b < cell.len() && cell[a].0 < cell[b].0 {
                cell.swap(a, b);
            }
        }
        let near = self.in_cell(base, cell);
        let Some((past, stride)) = line.first() else { return near };
        let far = self.in_cell(base + stride, cell);
        std::array::from_fn(|output| near[output] + (far[output] - near[output]) * past)
    }

    /// The color past node `base` by each of `steps`, in descending order.
    fn in_cell(&self, base: usize, steps: &[(f32, usize)]) -> Channels {
        let mut from = self.nodes[base];
        let mut out = from;
        let mut at = base;
        for &(past, stride) in steps {
            at += stride;
            let to = self.nodes[at];
            for ((sum, to), from) in out.iter_mut().zip(to).zip(from) {
                *sum += (to - from) * past;
            }
            from = to;
        }
        out
    }
}

// ========================================================================
// Color arithmetic
// ========================================================================

/// The XYZ, under D50, of an L*a*b* color.
pub(super) fn lab_to_xyz([l, a, b]: [f32; 3]) -> [f32; 3] {
    let fy = (l + LAB_L_OFFSET) / LAB_L_SCALE;
    let axes = [fy + a / LAB_A_SCALE, fy, fy - b / LAB_B_SCALE];
    std::array::from_fn(|axis| {
        let f = axes[axis];
        let share = if f > LAB_EPSILON { f * f * f } else { 3.0 * LAB_EPSILON * LAB_EPSILON * (f - 4.0 / 29.0) };
        D50[axis] * share
    })
}

/// The inverse of the curve [`lab_to_xyz`] takes each axis through.
fn lab_curve(share: f32) -> f32 {
    if share > LAB_EPSILON.powi(3) { share.cbrt() } else { share / (3.0 * LAB_EPSILON * LAB_EPSILON) + 4.0 / 29.0 }
}

/// The sRGB of a color in XYZ under D50, the nearest channel by channel
/// where sRGB has none.
pub(super) fn xyz_to_srgb(xyz: [f32; 3]) -> [f32; 3] {
    XYZ_TO_SRGB.map(|row| encode_srgb(dot(&row, xyz)))
}

/// From XYZ to linear sRGB, white staying white and `black` going to
/// black: black point compensation.
fn linear_matrix(black: [f32; 3]) -> Matrix {
    let mut matrix = [0.0; 12];
    for (row, to_channel) in XYZ_TO_SRGB.iter().enumerate() {
        let scaled: [f32; 3] = std::array::from_fn(|axis| to_channel[axis] * D50[axis] / (D50[axis] - black[axis]));
        matrix[row * 3..][..3].copy_from_slice(&scaled);
        matrix[9 + row] = -dot(&scaled, black);
    }
    matrix
}

fn dot(row: &[f32], column: [f32; 3]) -> f32 {
    row.iter().zip(column).map(|(factor, value)| factor * value).sum()
}

fn encode_srgb(light: f32) -> f32 {
    static ENCODED: LazyLock<Vec<f32>> = LazyLock::new(|| {
        let curve = |light: f32| {
            if light <= SRGB_LINEAR_LIMIT {
                light * SRGB_LINEAR_SCALE
            } else {
                (1.0 + SRGB_OFFSET) * light.powf(SRGB_GAMMA) - SRGB_OFFSET
            }
        };
        (0..=ENCODED_STEPS).map(|step| curve(f32::from(step) / f32::from(ENCODED_STEPS))).collect()
    });
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to the table")]
    let step = (light.clamp(0.0, 1.0) * f32::from(ENCODED_STEPS) + 0.5) as usize;
    ENCODED[step]
}

fn apply_matrix(matrix: &Matrix, [x, y, z, _]: Channels) -> Channels {
    let row = |at: usize| matrix[at * 3] * x + matrix[at * 3 + 1] * y + matrix[at * 3 + 2] * z + matrix[9 + at];
    [row(0), row(1), row(2), 0.0]
}

/// Where `x`, from 0 to 1, falls among `nodes` nodes, at least two: the
/// node before it, never the last, and how far past that node it is.
fn split(x: f32, nodes: usize) -> (usize, f32) {
    let last = nodes - 1;
    let position = x * fraction(last, 1);
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "from 0 to the last node")]
    let node = (position as usize).min(last - 1);
    (node, position - fraction(node, 1))
}

fn channels(components: &[f32]) -> Channels {
    let mut color = [0.0; MAX_CHANNELS];
    for (channel, component) in color.iter_mut().zip(components) {
        *channel = component.clamp(0.0, 1.0);
    }
    color
}

fn rgb([r, g, b, _]: Channels) -> [f32; 3] {
    [r, g, b]
}

// ========================================================================
// Reading
// ========================================================================

/// The data of the tag called `name`, to the end of the tag.
fn find_tag<'a>(data: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    let count = read_u32(data, TAG_TABLE)?.min(MAX_TAGS);
    let entry = data
        .get(TAG_TABLE + 4..)?
        .as_chunks::<TAG_ENTRY>()
        .0
        .iter()
        .take(count)
        .find(|entry| entry.starts_with(name))?;
    let (start, length) = (read_u32(entry, 4)?, read_u32(entry, 8)?);
    // A tag said to run past the end is read as far as it goes.
    data.get(start..start.saturating_add(length).min(data.len()))
}

/// An `XYZ ` tag's color.
fn read_xyz(tag: &[u8]) -> Option<[f32; 3]> {
    if tag.get(..4)? != b"XYZ " {
        return None;
    }
    let at = |index: usize| read_fixed(tag, TYPE_HEADER + index * 4);
    Some([at(0)?, at(1)?, at(2)?])
}

/// `count` samples of one or two bytes, each as a share of the largest.
fn read_samples(data: &[u8], at: usize, count: usize, width: usize) -> Option<Vec<f32>> {
    let bytes = data.get(at..at.checked_add(count.checked_mul(width)?)?)?;
    Some(match width {
        1 => bytes.iter().map(|&sample| f32::from(sample) / f32::from(u8::MAX)).collect(),
        _ => bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&sample| f32::from(u16::from_be_bytes(sample)) / f32::from(u16::MAX))
            .collect(),
    })
}

fn read_u16(data: &[u8], at: usize) -> Option<usize> {
    data.get(at..)?.first_chunk().map(|&bytes| usize::from(u16::from_be_bytes(bytes)))
}

fn read_u32(data: &[u8], at: usize) -> Option<usize> {
    data.get(at..)?.first_chunk().and_then(|&bytes| usize::try_from(u32::from_be_bytes(bytes)).ok())
}

/// A signed number with 16 bits after the point.
#[expect(clippy::cast_precision_loss, reason = "f32 keeps more digits than a color needs")]
fn read_fixed(data: &[u8], at: usize) -> Option<f32> {
    data.get(at..)?.first_chunk().map(|&bytes| i32::from_be_bytes(bytes) as f32 / 65536.0)
}

#[expect(clippy::cast_precision_loss, reason = "node counts and 16-bit values, which f32 holds exactly")]
fn fraction(part: usize, whole: usize) -> f32 {
    part as f32 / whole as f32
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A device color and its sRGB, a byte a channel.
    type Expected<'a> = (&'a [u8], [u8; 3]);

    /// The white every test profile states.
    const WHITE: ([u8; 4], [f32; 3]) = (*b"wtpt", D50);

    fn fixed(values: &[f32]) -> Vec<u8> {
        #[expect(clippy::cast_possible_truncation, reason = "test values are small")]
        values.iter().flat_map(|value| ((value * 65536.0).round() as i32).to_be_bytes()).collect()
    }

    fn words(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_be_bytes()).collect()
    }

    fn xyz(values: [f32; 3]) -> Vec<u8> {
        [b"XYZ \0\0\0\0".to_vec(), fixed(&values)].concat()
    }

    /// A profile of `class` that takes `space` to `connection` by `tags`.
    fn profile(class: &[u8], space: &[u8], connection: &[u8], tags: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut header = vec![0_u8; TAG_TABLE];
        header[8] = 2;
        header[12..16].copy_from_slice(class);
        header[DEVICE_SPACE..DEVICE_SPACE + 4].copy_from_slice(space);
        header[CONNECTION_SPACE..CONNECTION_SPACE + 4].copy_from_slice(connection);
        header[SIGNATURE..SIGNATURE + 4].copy_from_slice(b"acsp");
        let number = |value: usize| u32::try_from(value).unwrap().to_be_bytes();
        let mut table = number(tags.len()).to_vec();
        let mut data = Vec::new();
        for (name, tag) in tags {
            table.extend_from_slice(name);
            table.extend_from_slice(&number(TAG_TABLE + 4 + tags.len() * TAG_ENTRY + data.len()));
            table.extend_from_slice(&number(tag.len()));
            data.extend_from_slice(tag);
            data.resize(data.len().next_multiple_of(4), 0);
        }
        [header, table, data].concat()
    }

    /// Adobe RGB (1998)'s primaries and curve.
    fn wide_rgb() -> Vec<u8> {
        let gamma = [b"curv\0\0\0\0\0\0\0\x01".to_vec(), words(&[563])].concat();
        let tags = [
            (*b"rXYZ", xyz([0.609_74, 0.311_11, 0.019_47])),
            (*b"gXYZ", xyz([0.205_28, 0.625_67, 0.060_87])),
            (*b"bXYZ", xyz([0.149_19, 0.063_22, 0.744_57])),
            (*b"rTRC", gamma.clone()),
            (*b"gTRC", gamma.clone()),
            (*b"bTRC", gamma),
            (WHITE.0, xyz(WHITE.1)),
        ];
        profile(b"mntr", b"RGB ", b"XYZ ", &tags)
    }

    /// An `mft2` tag with straight curves around a grid of two nodes a side.
    fn wide_table(inputs: u8, outputs: u8, nodes: &[u16]) -> Vec<u8> {
        let straight = |count: u8| words(&[0, u16::MAX]).repeat(usize::from(count));
        [
            b"mft2\0\0\0\0".to_vec(),
            vec![inputs, outputs, 2, 0],
            fixed(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            words(&[2, 2]),
            straight(inputs),
            words(nodes),
            straight(outputs),
        ]
        .concat()
    }

    /// A press whose black ink darkens most, and which prints black with
    /// half of the other inks.
    pub(in crate::internal::content) fn press() -> Vec<u8> {
        let nodes: Vec<u16> = (0..16_u16)
            .flat_map(|node| {
                let [c, m, y, k] = [node >> 3 & 1, node >> 2 & 1, node >> 1 & 1, node & 1];
                [0xFF00 >> (c + m + 3 * k), 0x8000 + 0x2000 * m - 0x1800 * c, 0x8000 + 0x3000 * y - 0x2800 * c]
            })
            .collect();
        let printed = [[0x8000, 0x8000, 0x8000, u16::MAX].repeat(4), vec![0; 16]].concat();
        let tags = [
            (*b"A2B0", wide_table(4, 3, &nodes)),
            (*b"A2B1", wide_table(4, 3, &nodes)),
            (*b"B2A0", wide_table(3, 4, &printed)),
            (WHITE.0, xyz(WHITE.1)),
        ];
        profile(b"prtr", b"CMYK", b"Lab ", &tags)
    }

    /// RGB through every stage an `mAB ` tag may have: sRGB's curves, a
    /// grid, straight curves, a matrix that lifts L*, and straight curves.
    fn staged() -> Vec<u8> {
        let curve =
            [b"para\0\0\0\0\0\x03\0\0".to_vec(), fixed(&[2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.040_45])]
                .concat();
        let straight = b"curv\0\0\0\0\0\0\0\0".repeat(3);
        let matrix = fixed(&[0.9, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.1, 0.0, 0.0]);
        let mut grid = [vec![2, 2, 2], vec![0; 13], vec![1, 0, 0, 0]].concat();
        for node in 0..8_u8 {
            let [r, g, b] = [node >> 2 & 1, node >> 1 & 1, node & 1];
            grid.extend_from_slice(&[76 * r + 153 * g + 26 * b, 128 + 50 * r - 50 * g, 128 + 50 * g - 50 * b]);
        }
        let mut tag = b"mAB \0\0\0\0\x03\x03\0\0".to_vec();
        let mut data = Vec::new();
        for part in [straight.clone(), matrix, straight, grid, curve.repeat(3)] {
            tag.extend_from_slice(&u32::try_from(32 + data.len()).unwrap().to_be_bytes());
            data.extend_from_slice(&part);
        }
        tag.extend_from_slice(&data);
        profile(b"mntr", b"RGB ", b"Lab ", &[(*b"A2B1", tag), (WHITE.0, xyz(WHITE.1))])
    }

    fn gray() -> Vec<u8> {
        let curve = [b"curv\0\0\0\0\0\0\0\x03".to_vec(), words(&[0, 0x2000, u16::MAX])].concat();
        profile(b"mntr", b"GRAY", b"XYZ ", &[(*b"kTRC", curve), (WHITE.0, xyz(WHITE.1))])
    }

    /// The colors LittleCMS 2.18 gives for the same profiles, with the
    /// relative colorimetric intent and black point compensation.
    #[test]
    fn test_each_kind_of_profile_converts_as_littlecms_does() {
        let cases: [(&str, Vec<u8>, &[Expected<'_>]); 4] = [
            (
                "a matrix",
                wide_rgb(),
                &[(&[200, 100, 50], [227, 100, 42]), (&[20, 40, 80], [0, 35, 80]), (&[255; 3], [255; 3])],
            ),
            (
                "a press's tables",
                press(),
                &[
                    (&[255; 4], [13, 0, 0]),
                    (&[200, 30, 90, 40], [75, 131, 147]),
                    (&[0, 180, 255, 0], [210, 139, 65]),
                    (&[30, 60, 20, 100], [152, 142, 146]),
                ],
            ),
            ("stages", staged(), &[(&[200, 100, 50], [108, 55, 64]), (&[20, 40, 80], [3, 11, 18]), (&[0; 3], [0; 3])]),
            ("a gray curve", gray(), &[(&[90], [84; 3]), (&[200], [207; 3])]),
        ];
        for (name, data, colors) in cases {
            for (color, expected) in colors {
                let profile = IccProfile::read(&data, color.len()).unwrap();
                let shares: Vec<f32> = color.iter().map(|&value| f32::from(value) / 255.0).collect();
                let converted =
                    [profile.to_rgb(&shares), profile.for_bytes(&vec![(0.0, 1.0); color.len()]).to_rgb(color)];
                for rgb in converted {
                    let near =
                        rgb.iter().zip(expected).all(|(value, &level)| (value * 255.0 - f32::from(level)).abs() <= 1.0);
                    assert!(near, "{name} {color:?}: {:?}, not {expected:?}", rgb.map(|value| value * 255.0));
                }
            }
        }
    }

    #[test]
    fn test_damaged_profiles_do_not_read() {
        let data = press();
        assert_eq!(IccProfile::read(&data, 3), None, "a press read as RGB");
        // Cut inside the grid, which the grid's size then promises too much of.
        assert_eq!(IccProfile::read(&data[..300], 4), None, "cut short");
    }
}
