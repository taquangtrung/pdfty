//! Generic refinement regions (ITU-T T.88, 6.3): a bitmap coded by how it
//! differs from another.

use super::super::mq::{Context, MqDecoder};
use super::super::work::{Failure, Fields, Work};
use super::bitmap::{Bitmap, bits_at};
use super::{RegionInfo, read_places};

// ========================================================================
// Constants
// ========================================================================

/// How many contexts the first template has, the larger of the two.
const CONTEXTS: usize = 1 << 13;

// ========================================================================
// Data Structures
// ========================================================================

/// How a refinement is coded.
#[derive(Clone, Copy, Debug)]
pub(super) struct Refinement {
    /// Where the adaptive pixels lie; `None` for the second template,
    /// which has none.
    places: Option<[(i16, i8); 2]>,
    /// Whether pixels the reference foretells are left out where a row
    /// says so.
    typical: bool,
}

/// The bitmap refined, and where its top left pixel lies in the new one.
#[derive(Clone, Copy, Debug)]
pub(super) struct Reference<'a> {
    pub(super) bitmap: &'a Bitmap,
    pub(super) x: i64,
    pub(super) y: i64,
}

// ========================================================================
// Refinement
// ========================================================================

impl Refinement {
    /// Reads the adaptive pixels' places, which only the first template,
    /// 0, takes.
    pub(super) fn read(template: u16, fields: &mut Fields<'_>) -> Result<Self, Failure> {
        let places = if template == 0 { Some(read_places(fields)?) } else { None };
        Ok(Self { places, typical: false })
    }

    pub(super) fn contexts() -> Vec<Context> {
        vec![Context::default(); CONTEXTS]
    }

    /// Decodes a bitmap of `width` by `height` pixels.
    pub(super) fn decode(
        self,
        [width, height]: [u32; 2],
        reference: Reference<'_>,
        coded: &mut MqDecoder<'_>,
        contexts: &mut [Context],
        work: &mut Work<'_>,
    ) -> Result<Bitmap, Failure> {
        let mut bitmap = Bitmap::new(width, height, false, work)?;
        let mut foretold = false;
        let mut row = vec![0_u32; bitmap.row(0).len()];
        for y in 0..i64::from(height) {
            // A pixel takes a few times the work of a generic region's.
            work.spend(u64::from(width) * 2 + 1)?;
            // The context of only the reference's own pixel being black.
            let typical = if self.places.is_some() { 0x100 } else { 0x80 };
            foretold ^= self.typical && coded.decode(&mut contexts[typical]) == 1;
            row.fill(0);
            for x in 0..i64::from(width) {
                let pixel = self.decode_pixel(&bitmap, &row, reference, (x, y), foretold, coded, contexts);
                row[(x / 32) as usize] |= pixel << (31 - x % 32);
            }
            bitmap.row_mut(y as u32).copy_from_slice(&row);
        }
        Ok(bitmap)
    }

    #[expect(clippy::too_many_arguments, reason = "the state of one loop")]
    fn decode_pixel(
        self,
        bitmap: &Bitmap,
        row: &[u32],
        reference: Reference<'_>,
        (x, y): (i64, i64),
        foretold: bool,
        coded: &mut MqDecoder<'_>,
        contexts: &mut [Context],
    ) -> u32 {
        // Three pixels in a row, the middle one at `x`.
        let three = |row: &[u32], x: i64| bits_at(row, x - 1) >> 29;
        let (from_x, from_y) = (x - reference.x, y - reference.y);
        let [over, level, under] = [-1, 0, 1].map(|dy| three(reference.bitmap.row(from_y + dy), from_x));
        if foretold && over == level && level == under && matches!(level, 0 | 7) {
            return level & 1;
        }
        let left = three(row, x) >> 2;
        let above = three(bitmap.row(y - 1), x);
        let context = if let Some([(ax, ay), (rx, ry)]) = self.places {
            let own = if ay == 0 {
                bits_at(row, x + i64::from(ax)) >> 31
            } else {
                bitmap.get(x + i64::from(ax), y + i64::from(ay))
            };
            let other = reference.bitmap.get(from_x + i64::from(rx), from_y + i64::from(ry));
            left | (above & 3) << 1
                | own << 3
                | (under & 3) << 4
                | under >> 2 << 6
                | level << 7
                | (over & 3) << 10
                | other << 12
        } else {
            left | above << 1 | (under & 3) << 4 | level << 6 | (over >> 1 & 1) << 9
        };
        coded.decode(&mut contexts[context as usize])
    }
}

/// Decodes the data of a refinement region segment after its `info`, whose
/// reference is `bitmap`.
pub(super) fn decode_segment(
    mut fields: Fields<'_>,
    info: RegionInfo,
    bitmap: &Bitmap,
    work: &mut Work<'_>,
) -> Result<Bitmap, Failure> {
    let flags = fields.byte()?;
    let mut refinement = Refinement::read((flags & 1).into(), &mut fields)?;
    refinement.typical = flags & 2 != 0;
    let reference = Reference { bitmap, x: 0, y: 0 };
    let mut coded = MqDecoder::new(fields.0);
    refinement.decode([info.width, info.height], reference, &mut coded, &mut Refinement::contexts(), work)
}
