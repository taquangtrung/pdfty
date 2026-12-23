//! Pattern dictionaries and halftone regions (ITU-T T.88, 6.6 and 6.7): a
//! grid of gray values, each drawn as a pattern.

use super::super::mq::MqDecoder;
use super::super::work::{Failure, Fields, Work};
use super::bitmap::{Bitmap, Operator};
use super::generic::{Generic, decode_mmr};
use super::text::symbol_bits;
use super::{RegionInfo, Stored};

// ========================================================================
// Data Structures
// ========================================================================

/// Where the patterns of a halftone go, in 256ths of a pixel.
#[derive(Clone, Copy, Debug)]
struct Grid {
    height: u32,
    /// From one column to the next: this far right, and up from one row
    /// to the next.
    step_x: i64,
    /// From one row to the next: this far right; and this far up from one
    /// column to the next.
    step_y: i64,
    width: u32,
    x: i64,
    y: i64,
}

// ========================================================================
// Decoding
// ========================================================================

/// Decodes the data of a pattern dictionary segment: its patterns, which
/// lie side by side in one bitmap.
pub(super) fn decode_patterns(mut fields: Fields<'_>, work: &mut Work<'_>) -> Result<Vec<Bitmap>, Failure> {
    let flags = fields.byte()?;
    let (width, height) = (fields.byte()?, fields.byte()?);
    let count = fields.word()?.checked_add(1).ok_or(Failure::Exhausted)?;
    work.spend(count.into())?;
    let size = [count.checked_mul(width.into()).ok_or(Failure::Exhausted)?, height.into()];
    let all = if flags & 1 != 0 {
        decode_mmr(size, fields.0, work)?.0
    } else {
        let template = flags >> 1 & 3;
        // The first adaptive pixel is the same one of the pattern before.
        let places = [(-i16::from(width), 0), (-3, -1), (2, -2), (-2, -2)];
        let generic = Generic::new(template, &places[..if template == 0 { 4 } else { 1 }]);
        generic.decode(size, &mut MqDecoder::new(fields.0), &mut generic.contexts(), work)?
    };
    (0..count).map(|index| all.columns(index * u32::from(width), width.into(), work)).collect()
}

/// Decodes the data of a halftone region segment after its `info`.
pub(super) fn decode_segment(
    mut fields: Fields<'_>,
    info: RegionInfo,
    referred: &[&Stored],
    work: &mut Work<'_>,
) -> Result<Bitmap, Failure> {
    let flags = fields.byte()?;
    let (width, height) = (fields.word()?, fields.word()?);
    let (x, y) = (fields.signed_word()?.into(), fields.signed_word()?.into());
    let grid = Grid { height, step_x: fields.half()?.into(), step_y: fields.half()?.into(), width, x, y };
    let patterns = referred.iter().find_map(|stored| match stored {
        Stored::Patterns(patterns) => Some(patterns),
        Stored::Region(_) | Stored::Symbols(_) | Stored::Table(_) => None,
    });
    let patterns = patterns.ok_or(Failure::Damaged("a halftone without patterns"))?;
    let first = patterns.first().ok_or(Failure::Damaged("a halftone without patterns"))?;
    let mut region = Bitmap::new(info.width, info.height, flags & 0x80 != 0, work)?;
    let skip = if flags & 8 != 0 { Some(grid.outside(&region, first, work)?) } else { None };
    let planes = decode_planes(fields.0, flags, [width, height], symbol_bits(patterns.len()), skip.as_ref(), work)?;
    let operator = Operator::from_bits(flags >> 4 & 7);
    for row in 0..height {
        for column in 0..width {
            if skip.as_ref().is_some_and(|skip| skip.get(column.into(), row.into()) == 1) {
                continue;
            }
            // The planes go from the highest bit down.
            let gray = planes.iter().fold(0, |gray, plane| gray << 1 | plane.get(column.into(), row.into()) as usize);
            let pattern = &patterns[gray.min(patterns.len() - 1)];
            let (x, y) = grid.place(column, row);
            region.draw(pattern, x, y, operator, work)?;
        }
    }
    Ok(region)
}

/// Decodes the `count` bit planes of the gray values, the highest first.
/// Each but it is coded as how it differs from the one before.
fn decode_planes(
    data: &[u8],
    flags: u8,
    size: [u32; 2],
    count: u32,
    skip: Option<&Bitmap>,
    work: &mut Work<'_>,
) -> Result<Vec<Bitmap>, Failure> {
    let template = flags >> 1 & 3;
    let places = [(if template <= 1 { 3 } else { 2 }, -1), (-3, -1), (2, -2), (-2, -2)];
    let mut generic = Generic::new(template, &places[..if template == 0 { 4 } else { 1 }]);
    generic.skip = skip;
    let (mut coded, mut contexts) = (MqDecoder::new(data), generic.contexts());
    let mut rest = data;
    let mut decoded: Vec<Bitmap> = Vec::new();
    for _ in 0..count {
        let mut plane = if flags & 1 != 0 {
            let (plane, used) = decode_mmr(size, rest, work)?;
            rest = &rest[used..];
            plane
        } else {
            generic.decode(size, &mut coded, &mut contexts, work)?
        };
        if let Some(above) = decoded.last() {
            plane.draw(above, 0, 0, Operator::Xor, work)?;
        }
        decoded.push(plane);
    }
    Ok(decoded)
}

impl Grid {
    /// Where the pattern of a column and row goes, in pixels.
    fn place(&self, column: u32, row: u32) -> (i64, i64) {
        let (column, row) = (i64::from(column), i64::from(row));
        let x = self.x + row * self.step_y + column * self.step_x;
        let y = self.y + row * self.step_x - column * self.step_y;
        (x >> 8, y >> 8)
    }

    /// The places whose `pattern` lies wholly outside `region`, as black
    /// pixels: they are not coded.
    fn outside(&self, region: &Bitmap, pattern: &Bitmap, work: &mut Work<'_>) -> Result<Bitmap, Failure> {
        let mut outside = Bitmap::new(self.width, self.height, false, work)?;
        for row in 0..self.height {
            work.spend(self.width.into())?;
            for column in 0..self.width {
                let (x, y) = self.place(column, row);
                let is_outside = x + i64::from(pattern.width) <= 0
                    || x >= region.width.into()
                    || y + i64::from(pattern.height) <= 0
                    || y >= region.height.into();
                outside.row_mut(row)[column as usize / 32] |= u32::from(is_outside) << (31 - column % 32);
            }
        }
        Ok(outside)
    }
}
