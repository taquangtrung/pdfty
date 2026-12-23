//! Generic regions (ITU-T T.88, 6.2): a bitmap whose every pixel is coded
//! by the pixels before it.

use super::super::ccitt::{Coding, Fax};
use super::super::mq::{Context, MqDecoder};
use super::super::work::{Failure, Fields, Work};
use super::bitmap::{Bitmap, bits_at};
use super::{RegionInfo, read_places};

// ========================================================================
// Constants
// ========================================================================

/// The templates, by number.
const TEMPLATES: [Template; 4] = [
    Template {
        before: 4,
        above: (-3, 3),
        two_above: (-2, 2),
        adaptive: &[(3, -1), (-3, -1), (2, -2), (-2, -2)],
        typical: 0x9B25,
    },
    Template { before: 3, above: (-2, 3), two_above: (-1, 2), adaptive: &[(3, -1)], typical: 0x0795 },
    Template { before: 2, above: (-2, 2), two_above: (-1, 1), adaptive: &[(2, -1)], typical: 0x00E5 },
    Template { before: 4, above: (-3, 2), two_above: (0, -1), adaptive: &[(2, -1)], typical: 0x0195 },
];

/// The flag of the extended first template.
const EXTENDED_FLAG: u8 = 0x10;

/// Where the twelve adaptive pixels of the extended first template lie
/// when they make it the same as the plain one.
const EXTENDED: [(i16, i8); 12] =
    [(-2, 0), (0, -2), (-2, -1), (-1, -2), (1, -2), (2, -1), (-3, 0), (-4, 0), (2, -2), (3, -1), (-2, -2), (-3, -1)];

// ========================================================================
// Data Structures
// ========================================================================

/// Which pixels make up a pixel's context. The context's lowest bits are
/// the pixels to the left, the nearest lowest, then those of the row above
/// and those of the row above it, the rightmost lowest.
struct Template {
    /// The first and last pixels of the row above, from the one coded.
    above: (i16, i16),
    /// Where the pixels that a stream may move lie otherwise.
    adaptive: &'static [(i16, i8)],
    /// How many pixels to the left there are.
    before: u32,
    /// The first and last pixels of the row two above; the last is before
    /// the first when there are none.
    two_above: (i16, i16),
    /// The context of the bit that says a row is the same as the last.
    typical: usize,
}

/// How a generic region is coded.
pub(super) struct Generic<'a> {
    /// The adaptive pixels away from their usual places: the context bit
    /// each takes, and where it lies.
    moved: Vec<(u32, (i16, i8))>,
    /// Pixels not coded, which are white.
    pub(super) skip: Option<&'a Bitmap>,
    /// Whether the data is cut short, so that rows past its end are no more
    /// than noise.
    is_cut: bool,
    template: &'static Template,
    /// Whether rows the same as the last are coded as one bit.
    typical: bool,
}

// ========================================================================
// Template
// ========================================================================

impl Template {
    /// The bit of the context the pixel at `place` has.
    fn bit(&self, (x, y): (i16, i8)) -> u32 {
        let from = |last: i16| u32::from((last - x).unsigned_abs());
        match y {
            0 => u32::from(x.unsigned_abs()) - 1,
            -1 => self.before + from(self.above.1),
            _ => self.before + span(self.above) + from(self.two_above.1),
        }
    }

    fn context_bits(&self) -> u32 {
        self.before + span(self.above) + span(self.two_above)
    }
}

/// How many pixels there are from the first to the last.
fn span((first, last): (i16, i16)) -> u32 {
    u32::from((last + 1 - first).unsigned_abs())
}

// ========================================================================
// Generic
// ========================================================================

impl Generic<'_> {
    /// A region of the template `number`, with its adaptive pixels at
    /// `places`.
    pub(super) fn new(number: u8, places: &[(i16, i8)]) -> Self {
        let template = &TEMPLATES[usize::from(number)];
        let usual = if places.len() == EXTENDED.len() { &EXTENDED } else { template.adaptive };
        let moved = usual.iter().zip(places).filter(|(usual, place)| usual != place);
        Self {
            moved: moved.map(|(&usual, &place)| (template.bit(usual), place)).collect(),
            is_cut: false,
            skip: None,
            template,
            typical: false,
        }
    }

    /// Reads the adaptive pixels' places that the template `number` takes.
    pub(super) fn read(number: u8, fields: &mut Fields<'_>) -> Result<Self, Failure> {
        Ok(match number {
            0 => Self::new(number, &read_places::<4>(fields)?),
            _ => Self::new(number, &read_places::<1>(fields)?),
        })
    }

    pub(super) fn contexts(&self) -> Vec<Context> {
        vec![Context::default(); 1 << self.template.context_bits()]
    }

    /// Decodes a bitmap of `width` by `height` pixels.
    pub(super) fn decode(
        &self,
        [width, height]: [u32; 2],
        coded: &mut MqDecoder<'_>,
        contexts: &mut [Context],
        work: &mut Work<'_>,
    ) -> Result<Bitmap, Failure> {
        let mut bitmap = Bitmap::new(width, height, false, work)?;
        let mut same = false;
        // The row being decoded; each pixel is read back as those after it
        // are coded.
        let mut row = vec![0_u32; bitmap.row(0).len()];
        for y in 0..height {
            work.spend(u64::from(width) + 1)?;
            same ^= self.typical && coded.decode(&mut contexts[self.template.typical]) == 1;
            if same {
                bitmap.copy_row_above(y);
                continue;
            }
            row.fill(0);
            self.decode_row(&bitmap, y.into(), &mut row, coded, contexts);
            if self.is_cut && coded.is_at_end() {
                break;
            }
            bitmap.row_mut(y).copy_from_slice(&row);
        }
        Ok(bitmap)
    }

    fn decode_row(
        &self,
        bitmap: &Bitmap,
        y: i64,
        row: &mut [u32],
        coded: &mut MqDecoder<'_>,
        contexts: &mut [Context],
    ) {
        let Template { above, before, two_above, .. } = *self.template;
        let (one, two) = (bitmap.row(y - 1), bitmap.row(y - 2));
        let (one_count, two_count) = (span(above), span(two_above));
        // Each row's pixels in the context, which move along by one as each
        // pixel is decoded.
        let window = |row: &[u32], first: i16, count: u32| {
            (u64::from(bits_at(row, first.into())) >> (u32::BITS - count)) as usize
        };
        let mut one_bits = window(one, above.0, one_count);
        let mut two_bits = window(two, two_above.0, two_count);
        let mut left = 0_usize;
        let (one_mask, two_mask, left_mask) = ((1 << one_count) - 1, (1 << two_count) - 1, (1 << before) - 1);
        let two_shift = before + one_count;
        let mut width = bitmap.width;
        for index in 0..row.len() {
            let start = index as i64 * i64::from(u32::BITS);
            // The next pixels to come into each row's part of the context.
            let mut one_next = bits_at(one, start + i64::from(above.1) + 1);
            let mut two_next = bits_at(two, start + i64::from(two_above.1) + 1);
            let mut skipped = self.skip.map_or(0, |skip| skip.row(y)[index]);
            let count = width.min(u32::BITS);
            width -= count;
            // Most of a page is white, with nothing near.
            let near = left & left_mask | one_bits | two_bits | (one_next | two_next | skipped) as usize;
            if near == 0 && self.moved.is_empty() && coded.skip_zeros(contexts[0], count) {
                row[index] = 0;
                left = 0;
                continue;
            }
            let mut word = 0;
            for bit in 0..count {
                let mut pixel = 0;
                if skipped >> 31 == 0 {
                    let mut context = left & left_mask | one_bits << before | two_bits << two_shift;
                    if !self.moved.is_empty() {
                        row[index] = word;
                        context = self.with_moved(context, bitmap, row, start + i64::from(bit), y);
                    }
                    pixel = coded.decode(&mut contexts[context]);
                }
                word |= pixel << (31 - bit);
                left = left << 1 | pixel as usize;
                one_bits = (one_bits << 1 | (one_next >> 31) as usize) & one_mask;
                two_bits = (two_bits << 1 | (two_next >> 31) as usize) & two_mask;
                one_next <<= 1;
                two_next <<= 1;
                skipped <<= 1;
            }
            row[index] = word;
        }
    }

    /// `context` with the adaptive pixels taken from where they were moved.
    fn with_moved(&self, context: usize, bitmap: &Bitmap, row: &[u32], x: i64, y: i64) -> usize {
        self.moved.iter().fold(context, |context, &(bit, (dx, dy))| {
            let from = if dy == 0 { row } else { bitmap.row(y + i64::from(dy)) };
            let pixel = bits_at(from, x + i64::from(dx)) >> 31;
            context & !(1 << bit) | (pixel as usize) << bit
        })
    }
}

/// Decodes a bitmap coded as MMR, that is as a Group 4 fax, and says how
/// many bytes it took.
pub(super) fn decode_mmr(
    [width, height]: [u32; 2],
    data: &[u8],
    work: &mut Work<'_>,
) -> Result<(Bitmap, usize), Failure> {
    let mut bitmap = Bitmap::new(width, height, false, work)?;
    work.spend(u64::from(width) * u64::from(height) / 8 + u64::from(height))?;
    let fax = Fax { coding: Coding::Group4, columns: width, rows: height, rows_on_bytes: false };
    let mut y = 0;
    let used = fax.decode(data, |changes| {
        bitmap.set_row_changes(y, changes);
        y += 1;
    });
    Ok((bitmap, used))
}

/// How many bytes a generic region's flags say place its adaptive pixels;
/// `None` if it is coded as MMR.
pub(super) fn places_len(flags: u8) -> Option<usize> {
    let places = match (flags & 1, flags >> 1 & 3, flags & EXTENDED_FLAG) {
        (1, ..) => return None,
        (_, 0, 0) => TEMPLATES[0].adaptive.len(),
        (_, 0, _) => EXTENDED.len(),
        (..) => 1,
    };
    Some(places * 2)
}

/// Decodes the data of a generic region segment after its `info`.
pub(super) fn decode_segment(mut fields: Fields<'_>, info: RegionInfo, work: &mut Work<'_>) -> Result<Bitmap, Failure> {
    let flags = fields.byte()?;
    let size = [info.width, info.height];
    if flags & 1 != 0 {
        return decode_mmr(size, fields.0, work).map(|(bitmap, _)| bitmap);
    }
    let number = flags >> 1 & 3;
    let mut generic = if number == 0 && flags & EXTENDED_FLAG != 0 {
        Generic::new(number, &read_places::<12>(&mut fields)?)
    } else {
        Generic::read(number, &mut fields)?
    };
    generic.typical = flags & 8 != 0;
    generic.is_cut = info.is_cut;
    generic.decode(size, &mut MqDecoder::new(fields.0), &mut generic.contexts(), work)
}
