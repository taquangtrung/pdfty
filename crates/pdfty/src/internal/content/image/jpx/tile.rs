//! Tiles: from the packets' code-blocks through the wavelets to samples.

use super::super::work::{BYTE_WORK, Failure, Work};
use super::blocks::{Band, BlockDecoder, MAX_PLANES};
use super::codestream::{Area, Codestream, ComponentSettings, ComponentSize, TileData};
use super::packets::{BandArea, Resolution, TileComponent, read_packets};
use super::wavelet::{Coefficient, Level, join_levels};

// ========================================================================
// Constants
// ========================================================================

/// The bits a sample is kept in, at most.
pub(super) const MAX_KEPT_DEPTH: u8 = 16;

// The irreversible mix of components: how much of red-less-luma red is, of
// both green is, and of blue-less-luma blue is.
const RED_BY_RED: f32 = 1.402;
const GREEN_BY_BLUE: f32 = 0.344_13;
const GREEN_BY_RED: f32 = 0.714_14;
const BLUE_BY_BLUE: f32 = 1.772;

// ========================================================================
// Data Structures
// ========================================================================

/// One component of the image.
pub(super) struct Plane {
    pub(super) height: u32,
    /// Its samples by row, from 0 up in at most [`MAX_KEPT_DEPTH`] bits.
    pub(super) samples: Vec<u16>,
    /// Its first column and row among its own places.
    pub(super) start: [u32; 2],
    pub(super) width: u32,
}

/// One component of a tile: its coefficients, and then its samples.
struct TilePlane {
    area: Area,
    values: Values,
}

enum Values {
    Real(Vec<f32>),
    Whole(Vec<i32>),
}

// ========================================================================
// Decoding
// ========================================================================

/// Decodes every tile, without the `dropped` highest levels.
pub(super) fn decode_planes(
    codestream: &Codestream<'_>,
    dropped: u32,
    work: &mut Work<'_>,
) -> Result<Vec<Plane>, Failure> {
    let size = &codestream.size;
    let mut planes = Vec::with_capacity(size.components.len());
    for component in &size.components {
        let area = size.image.map(|axis, at| at.div_ceil(component.step[axis])).halved(dropped);
        let count = u64::from(area.width()) * u64::from(area.height());
        work.spend(count * BYTE_WORK)?;
        // Tiles that are missing are gray, as coefficients of zero make them.
        let middle = 1 << (component.depth.min(MAX_KEPT_DEPTH) - 1);
        let samples = vec![middle; area.width() as usize * area.height() as usize];
        planes.push(Plane { height: area.height(), samples, start: area.start, width: area.width() });
    }
    let mut decoder = BlockDecoder::new();
    for tile in &codestream.tiles {
        match decode_tile(tile, codestream, dropped, &mut decoder, &mut planes, work) {
            Ok(()) | Err(Failure::Damaged(_)) => {}
            Err(failure @ (Failure::Cancelled | Failure::Exhausted)) => return Err(failure),
        }
    }
    Ok(planes)
}

fn decode_tile(
    tile: &TileData<'_>,
    codestream: &Codestream<'_>,
    dropped: u32,
    decoder: &mut BlockDecoder,
    planes: &mut [Plane],
    work: &mut Work<'_>,
) -> Result<(), Failure> {
    let tile_area = codestream.size.tile_area(tile.index);
    let sizes = &codestream.size.components;
    let mut components = Vec::with_capacity(sizes.len());
    for (size, settings) in sizes.iter().zip(&tile.settings.components) {
        let area = tile_area.map(|axis, at| at.div_ceil(size.step[axis]));
        components.push(lay_out(area, size, settings, dropped, tile.data.len(), work)?);
    }
    match read_packets(tile, tile_area.start, &mut components, work) {
        // What was read before the damage is still good.
        Ok(()) | Err(Failure::Damaged(_)) => {}
        Err(failure @ (Failure::Cancelled | Failure::Exhausted)) => return Err(failure),
    }
    let mut parts = Vec::with_capacity(components.len());
    for ((component, size), settings) in components.iter().zip(sizes).zip(&tile.settings.components) {
        let area = tile_area.map(|axis, at| at.div_ceil(size.step[axis])).halved(dropped);
        parts.push(decode_component(tile, component, area, size, settings, decoder, work)?);
    }
    if tile.settings.is_mixed {
        unmix(&mut parts);
    }
    for ((part, plane), size) in parts.iter().zip(planes).zip(sizes) {
        plane.place(part, size);
    }
    Ok(())
}

/// The resolutions of a component of a tile that lies in `area`.
fn lay_out(
    area: Area,
    size: &ComponentSize,
    settings: &ComponentSettings,
    dropped: u32,
    data_len: usize,
    work: &mut Work<'_>,
) -> Result<TileComponent, Failure> {
    let coding = &settings.coding;
    let levels = coding.levels;
    let mut resolutions = Vec::with_capacity(usize::from(levels) + 1);
    for index in 0..=levels {
        let below = u32::from(levels - index);
        let resolution = area.halved(below);
        let bands = if index == 0 {
            vec![BandArea { area: resolution, kind: Band::LowColumns, place: [0, 0] }]
        } else {
            // The next lower resolution takes the plane's first quarter.
            let lower = area.halved(below + 1);
            let low = [lower.width() as usize, lower.height() as usize];
            let band = |is_high: [bool; 2], kind: Band| BandArea {
                area: area.map(|axis, at| {
                    let shift = if is_high[axis] { 1_u64.checked_shl(below).unwrap_or(u64::MAX) } else { 0 };
                    halve_wide(u64::from(at).saturating_sub(shift), below + 1)
                }),
                kind,
                place: [0, 1].map(|axis| if is_high[axis] { low[axis] } else { 0 }),
            };
            vec![
                band([true, false], Band::LowRows),
                band([false, true], Band::LowColumns),
                band([true, true], Band::High),
            ]
        };
        resolutions.push(Resolution::new(
            resolution,
            bands,
            [coding.block_bits.map(u32::from), coding.precinct_bits(index)],
            size.step.map(|step| u64::from(step).checked_shl(below).unwrap_or(u64::MAX)),
            below >= dropped,
            data_len,
            work,
        )?);
    }
    Ok(TileComponent { resolutions, style: coding.style })
}

fn halve_wide(at: u64, levels: u32) -> u32 {
    at.div_ceil(1_u64.checked_shl(levels).unwrap_or(u64::MAX)) as u32
}

/// Decodes the coefficients of a component of a tile, and joins its
/// resolutions.
fn decode_component(
    tile: &TileData<'_>,
    component: &TileComponent,
    area: Area,
    size: &ComponentSize,
    settings: &ComponentSettings,
    decoder: &mut BlockDecoder,
    work: &mut Work<'_>,
) -> Result<TilePlane, Failure> {
    let row_len = area.width() as usize;
    let count = row_len * area.height() as usize;
    work.spend(count as u64 * BYTE_WORK * 2)?;
    let kept = component.resolutions.iter().filter(|resolution| resolution.is_kept).count() as u32;
    let levels: Vec<Level> = (1..kept)
        .map(|index| {
            let resolution = area.halved(kept - 1 - index);
            Level {
                is_odd: resolution.start.map(|start| start % 2 == 1),
                size: [resolution.width() as usize, resolution.height() as usize],
            }
        })
        .collect();
    let mut source = BlockSource { component, decoder, settings, size, tile };
    let values = if settings.coding.is_reversible {
        let mut plane = vec![0; count];
        source.decode_blocks(
            &mut plane,
            row_len,
            |value, _| (value & 0x7FFF_FFFF) as i32 >> 1,
            i32::wrapping_neg,
            work,
        )?;
        join_levels(&mut plane, row_len, &levels);
        Values::Whole(plane)
    } else {
        let mut plane = vec![0.0; count];
        source.decode_blocks(
            &mut plane,
            row_len,
            |value, step| (value & 0x7FFF_FFFF) as f32 * step,
            std::ops::Neg::neg,
            work,
        )?;
        join_levels(&mut plane, row_len, &levels);
        Values::Real(plane)
    };
    Ok(TilePlane { area, values })
}

/// What a component's code-blocks are decoded with.
struct BlockSource<'a> {
    component: &'a TileComponent,
    decoder: &'a mut BlockDecoder,
    settings: &'a ComponentSettings,
    size: &'a ComponentSize,
    tile: &'a TileData<'a>,
}

impl BlockSource<'_> {
    /// Decodes the code-blocks of the resolutions kept into `plane`.
    /// `convert` makes a coefficient of twice a magnitude and half the
    /// band's step, and `negate` changes its sign.
    fn decode_blocks<T: Coefficient>(
        &mut self,
        plane: &mut [T],
        row_len: usize,
        convert: impl Fn(u32, f32) -> T,
        negate: impl Fn(T) -> T,
        work: &mut Work<'_>,
    ) -> Result<(), Failure> {
        let mut joined = Vec::new();
        let shift = u32::from(self.settings.region_shift);
        let resolutions = self.component.resolutions.iter().zip(0_u8..).filter(|(resolution, _)| resolution.is_kept);
        for (resolution, index) in resolutions {
            for (band_index, band) in resolution.bands.iter().enumerate() {
                let quantization = &self.settings.quantization;
                let Some((exponent, mantissa)) = quantization.step(index, band_index) else {
                    return Err(Failure::Damaged("a band without a step"));
                };
                let planes = (u32::from(quantization.guard_bits) + u32::from(exponent)).saturating_sub(1) + shift;
                // The band's range is its component's and what the
                // transform adds.
                let gain = match (index, band.kind) {
                    (0, _) => 0,
                    (_, Band::LowColumns | Band::LowRows) => 1,
                    (_, Band::High) => 2,
                };
                let range = i32::from(self.size.depth) + gain - i32::from(exponent);
                let step = f32::powi(2.0, range) * (1.0 + f32::from(mantissa) / 2048.0) * 0.5;
                for precinct in &resolution.precincts {
                    let Some(blocks) = precinct.bands.get(band_index) else { continue };
                    for block in &blocks.blocks {
                        let segments = block.segments(&self.tile.data, &mut joined);
                        let planes = planes.saturating_sub(block.empty_planes);
                        if segments.is_empty() || planes == 0 || planes > MAX_PLANES {
                            continue;
                        }
                        let sides = [block.area.width() as usize, block.area.height() as usize];
                        let passes: u32 = segments.iter().map(|segment| segment.passes).sum();
                        work.spend((sides[0] * sides[1]) as u64 * u64::from(passes.min(planes * 3)))?;
                        let values =
                            self.decoder.decode(sides, band.kind, self.component.style, planes, segments.into_iter());
                        let x = band.place[0] + (block.area.start[0] - band.area.start[0]) as usize;
                        let y = band.place[1] + (block.area.start[1] - band.area.start[1]) as usize;
                        let rows = plane.chunks_mut(row_len).skip(y);
                        for (row, values) in rows.zip(values.chunks_exact(sides[0])) {
                            for (place, &value) in row[x..].iter_mut().zip(values) {
                                let magnitude = value & 0x7FFF_FFFF;
                                // What is in a region of interest was
                                // shifted above all else.
                                let is_shifted = shift > 0 && magnitude >> 1 >> shift != 0;
                                let coefficient =
                                    convert(if is_shifted { magnitude >> shift } else { magnitude }, step);
                                *place = if value == magnitude { coefficient } else { negate(coefficient) };
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Undoes the mix of a tile's first three components, if they are of one
/// size and kind.
fn unmix(parts: &mut [TilePlane]) {
    let [first, second, third, ..] = parts else { return };
    if first.area != second.area || first.area != third.area {
        return;
    }
    match (&mut first.values, &mut second.values, &mut third.values) {
        (Values::Whole(first), Values::Whole(second), Values::Whole(third)) => {
            for ((first, second), third) in first.iter_mut().zip(second).zip(third) {
                let (luma, blue, red) = (*first, *second, *third);
                let green = luma.wrapping_sub(blue.wrapping_add(red) >> 2);
                (*first, *second, *third) = (red.wrapping_add(green), green, blue.wrapping_add(green));
            }
        }
        (Values::Real(first), Values::Real(second), Values::Real(third)) => {
            for ((first, second), third) in first.iter_mut().zip(second).zip(third) {
                let (luma, blue, red) = (*first, *second, *third);
                *first = luma + RED_BY_RED * red;
                *second = luma - GREEN_BY_BLUE * blue - GREEN_BY_RED * red;
                *third = luma + BLUE_BY_BLUE * blue;
            }
        }
        (Values::Real(_) | Values::Whole(_), ..) => {}
    }
}

impl Plane {
    /// Puts a tile's `part` in its place, as samples from 0 up.
    fn place(&mut self, part: &TilePlane, size: &ComponentSize) {
        let row_len = part.area.width() as usize;
        if row_len == 0 {
            return;
        }
        let x = (part.area.start[0] - self.start[0]) as usize;
        let y = (part.area.start[1] - self.start[1]) as usize;
        let rows = self.samples.chunks_mut(self.width as usize).skip(y);
        // Signed samples are moved up too, so that the least is 0.
        let max = (1_i64 << size.depth) - 1;
        let middle = 1_i64 << (size.depth - 1);
        let spare = size.depth.saturating_sub(MAX_KEPT_DEPTH);
        match &part.values {
            Values::Whole(values) if spare == 0 => {
                let (middle, max) = (middle as i32, max as i32);
                for (row, values) in rows.zip(values.chunks_exact(row_len)) {
                    for (sample, &value) in row[x..].iter_mut().zip(values) {
                        *sample = value.saturating_add(middle).clamp(0, max) as u16;
                    }
                }
            }
            Values::Whole(values) => {
                for (row, values) in rows.zip(values.chunks_exact(row_len)) {
                    for (sample, &value) in row[x..].iter_mut().zip(values) {
                        *sample = ((i64::from(value) + middle).clamp(0, max) >> spare) as u16;
                    }
                }
            }
            Values::Real(values) => {
                let scale = f32::powi(0.5, spare.into());
                let (middle, max) = (middle as f32 * scale + 0.5, (max >> spare) as f32);
                for (row, values) in rows.zip(values.chunks_exact(row_len)) {
                    for (sample, &value) in row[x..].iter_mut().zip(values) {
                        *sample = (value * scale + middle).clamp(0.0, max) as u16;
                    }
                }
            }
        }
    }
}
