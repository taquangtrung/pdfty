//! JBIG2 decoding (ITU-T T.88): bilevel images coded as segments, which
//! draw text from dictionaries of symbols, halftones from dictionaries of
//! patterns, and plain bitmaps, onto a page.
//!
//! A segment that is damaged is left out and the rest drawn, so a page
//! shows what can be read of it.

mod bitmap;
mod generic;
mod halftone;
mod huffman;
mod integers;
mod refinement;
mod symbols;
mod text;

use std::collections::HashMap;
use std::rc::Rc;

pub(crate) use bitmap::Bitmap;

use super::work::{Failure, Fields, Work};
use bitmap::Operator;
use huffman::Table;
use symbols::SymbolDictionary;

// ========================================================================
// Constants
// ========================================================================

/// The length a generic region's segment states when its encoder did not
/// know it.
const UNKNOWN_LENGTH: u32 = u32::MAX;

/// The height a page states when its encoder did not know it.
const UNKNOWN_HEIGHT: u32 = u32::MAX;

/// Where a generic region's flags lie in its segment: after its size, place
/// and operator.
const GENERIC_FLAGS_AT: usize = 17;

/// What ends a generic region of unknown length, by how it is coded.
const MMR_END: [u8; 2] = [0x00, 0x00];
const ARITHMETIC_END: [u8; 2] = [0xFF, 0xAC];

/// The kind of the segment that describes a page.
const PAGE_KIND: u8 = 48;

/// The bytes of the row count that follows such a region.
const ROW_COUNT_LEN: usize = 4;

/// The flag of a region in colour, which no PDF image has.
const COLOUR_FLAG: u8 = 8;

/// The work of handling one segment, beside what it holds.
const SEGMENT_WORK: u64 = 64;

// ========================================================================
// Data Structures
// ========================================================================

/// A segment's header.
#[derive(Debug)]
struct Header {
    kind: u8,
    /// The length of its data, if known.
    len: Option<usize>,
    number: u32,
    /// The segments it refers to.
    refers_to: Vec<u32>,
}

/// What a segment leaves for later ones.
#[derive(Debug)]
enum Stored {
    Patterns(Vec<Bitmap>),
    /// An intermediate region, to be refined.
    Region(Bitmap),
    Symbols(SymbolDictionary),
    Table(Table),
}

/// Where a region goes on the page.
#[derive(Clone, Copy, Debug)]
struct RegionInfo {
    height: u32,
    /// Whether the segment's data is cut short.
    is_cut: bool,
    operator: Operator,
    width: u32,
    x: u32,
    y: u32,
}

#[derive(Debug)]
struct Page {
    bitmap: Bitmap,
    /// Whether pixels nothing is drawn on are black.
    black: bool,
    /// Whether the page grows as far down as is drawn.
    grows: bool,
}

/// The state between segments.
struct Decoder<'a, 'w> {
    /// What was wrong with the first segment left out.
    damage: Option<Failure>,
    /// Whether any region was drawn.
    has_drawn: bool,
    page: Option<Page>,
    stored: HashMap<u32, Stored>,
    work: &'w mut Work<'a>,
}

// ========================================================================
// Decoding
// ========================================================================

/// Decodes the page in `data`, as a PDF embeds it, with the segments in
/// `globals` before its own.
pub(crate) fn decode(data: &[u8], globals: Option<&[u8]>, work: &mut Work<'_>) -> Result<Bitmap, Failure> {
    let mut decoder = Decoder { damage: None, has_drawn: false, page: None, stored: HashMap::new(), work };
    for segments in globals.into_iter().chain([data]) {
        decoder.read_segments(segments)?;
    }
    match (decoder.page, decoder.damage) {
        (Some(_), Some(damage)) if !decoder.has_drawn => Err(damage),
        (Some(page), _) => Ok(page.bitmap),
        (None, damage) => Err(damage.unwrap_or(Failure::Damaged("no page"))),
    }
}

impl Decoder<'_, '_> {
    /// Reads every segment of `data`, up to one whose header is damaged or
    /// a second page, which no PDF image has.
    fn read_segments(&mut self, data: &[u8]) -> Result<(), Failure> {
        let mut fields = Fields(data);
        while !fields.0.is_empty() {
            self.work.spend(SEGMENT_WORK)?;
            let Ok(header) = Header::read(&mut fields) else { return Ok(()) };
            if header.kind == PAGE_KIND && self.page.is_some() {
                return Ok(());
            }
            let stated = header.len.or_else(|| find_end(fields.0)).unwrap_or(usize::MAX);
            let (segment, rest) = fields.0.split_at(stated.min(fields.0.len()));
            fields.0 = rest;
            match self.read_segment(&header, segment, segment.len() < stated) {
                Ok(()) => {}
                Err(damage @ Failure::Damaged(_)) => _ = self.damage.get_or_insert(damage),
                Err(failure @ (Failure::Cancelled | Failure::Exhausted)) => return Err(failure),
            }
        }
        Ok(())
    }

    fn read_segment(&mut self, header: &Header, data: &[u8], is_cut: bool) -> Result<(), Failure> {
        if is_cut {
            self.damage.get_or_insert(Failure::Damaged("a segment is cut short"));
        }
        let mut fields = Fields(data);
        match header.kind {
            0 => {
                let symbols = symbols::decode(fields, &header.referred(&self.stored), self.work)?;
                self.stored.insert(header.number, Stored::Symbols(symbols));
            }
            4 | 6 | 7 => {
                let info = RegionInfo::read(&mut fields)?;
                let region = text::decode_segment(fields, info, &header.referred(&self.stored), self.work)?;
                self.finish_region(header, info, region)?;
            }
            16 => {
                let patterns = halftone::decode_patterns(fields, self.work)?;
                self.stored.insert(header.number, Stored::Patterns(patterns));
            }
            20 | 22 | 23 => {
                let info = RegionInfo::read(&mut fields)?;
                let region = halftone::decode_segment(fields, info, &header.referred(&self.stored), self.work)?;
                self.finish_region(header, info, region)?;
            }
            36 | 38 | 39 => {
                let mut info = RegionInfo::read(&mut fields)?;
                info.is_cut = is_cut;
                if header.len.is_none()
                    && !is_cut
                    && let Some((body, rows)) = fields.0.split_last_chunk::<ROW_COUNT_LEN>()
                {
                    // The rows there turned out to be follow the data.
                    info.height = info.height.min(u32::from_be_bytes(*rows));
                    fields.0 = body;
                }
                let region = generic::decode_segment(fields, info, self.work)?;
                self.finish_region(header, info, region)?;
            }
            40 | 42 | 43 => {
                let info = RegionInfo::read(&mut fields)?;
                let region = self.refine(header, fields, info)?;
                self.finish_region(header, info, region)?;
            }
            PAGE_KIND => self.page = Some(Page::read(fields, self.work)?),
            50 => {
                let last = fields.word()?;
                if let Some(page) = self.page.as_mut().filter(|page| page.grows) {
                    page.bitmap.grow(last.saturating_add(1), page.black, self.work)?;
                }
            }
            53 => {
                self.stored.insert(header.number, Stored::Table(Table::read(data)?));
            }
            // The end of a page or of the file, profiles, and extensions,
            // which say nothing of what is drawn.
            _ => {}
        }
        Ok(())
    }

    /// Decodes a refinement region: of an intermediate region it refers
    /// to, or of what the page holds where it goes.
    fn refine(&mut self, header: &Header, fields: Fields<'_>, info: RegionInfo) -> Result<Bitmap, Failure> {
        let referred = header.refers_to.iter().find_map(|number| match self.stored.get(number) {
            Some(Stored::Region(region)) => Some(region),
            Some(Stored::Patterns(_) | Stored::Symbols(_) | Stored::Table(_)) | None => None,
        });
        if let Some(region) = referred {
            return refinement::decode_segment(fields, info, region, self.work);
        }
        let page = self.page.as_ref().ok_or(Failure::Damaged("no page to refine"))?;
        let mut under = Bitmap::new(info.width, info.height, false, self.work)?;
        under.draw(&page.bitmap, -i64::from(info.x), -i64::from(info.y), Operator::Replace, self.work)?;
        refinement::decode_segment(fields, info, &under, self.work)
    }

    /// Draws a decoded region, or keeps an intermediate one.
    fn finish_region(&mut self, header: &Header, info: RegionInfo, region: Bitmap) -> Result<(), Failure> {
        if matches!(header.kind, 4 | 20 | 36 | 40) {
            self.stored.insert(header.number, Stored::Region(region));
            return Ok(());
        }
        let page = self.page.as_mut().ok_or(Failure::Damaged("a region before the page"))?;
        self.has_drawn = true;
        if page.grows {
            page.bitmap.grow(info.y.saturating_add(region.height), page.black, self.work)?;
        }
        page.bitmap.draw(&region, info.x.into(), info.y.into(), info.operator, self.work)
    }
}

/// The length of a generic region's data whose segment does not say it:
/// up to the bytes that end its coding, and the row count after them.
fn find_end(data: &[u8]) -> Option<usize> {
    let flags = *data.get(GENERIC_FLAGS_AT)?;
    let (end, places) = match generic::places_len(flags) {
        None => (MMR_END, 0),
        Some(places) => (ARITHMETIC_END, places),
    };
    let start = GENERIC_FLAGS_AT + 1 + places;
    let at = data.get(start..)?.windows(end.len()).position(|bytes| bytes == end)?;
    Some(start + at + end.len() + ROW_COUNT_LEN)
}

// ========================================================================
// Segments
// ========================================================================

impl Header {
    fn read(fields: &mut Fields<'_>) -> Result<Self, Failure> {
        let number = fields.word()?;
        let flags = fields.byte()?;
        let count = match fields.byte()? {
            short @ ..0xE0 => u32::from(short >> 5),
            long => {
                let rest = fields.take(3)?;
                let count = u32::from_be_bytes([long & 0x1F, rest[0], rest[1], rest[2]]);
                // A bit for each segment referred to, and this one.
                fields.take((count as usize + 1).div_ceil(8))?;
                count
            }
        };
        let refers_to = (0..count)
            .map(|_| match number {
                ..=0x100 => fields.byte().map(u32::from),
                0x101..=0x1_0000 => fields.half().map(u32::from),
                _ => fields.word(),
            })
            .collect::<Result<_, _>>()?;
        // The page, which in a PDF is the only one.
        fields.take(if flags & 0x40 == 0 { 1 } else { 4 })?;
        let len = fields.word()?;
        let kind = flags & 0x3F;
        let len = if len == UNKNOWN_LENGTH && matches!(kind, 36 | 38 | 39) { None } else { Some(len as usize) };
        Ok(Self { kind, len, number, refers_to })
    }

    /// What the segments referred to left, in order.
    fn referred<'a>(&self, stored: &'a HashMap<u32, Stored>) -> Vec<&'a Stored> {
        self.refers_to.iter().filter_map(|number| stored.get(number)).collect()
    }
}

impl RegionInfo {
    fn read(fields: &mut Fields<'_>) -> Result<Self, Failure> {
        let [width, height, x, y] = [fields.word()?, fields.word()?, fields.word()?, fields.word()?];
        let flags = fields.byte()?;
        if flags & COLOUR_FLAG != 0 {
            return Err(Failure::Damaged("a region in colour"));
        }
        Ok(Self { height, is_cut: false, operator: Operator::from_bits(flags & 7), width, x, y })
    }
}

impl Page {
    fn read(mut fields: Fields<'_>, work: &mut Work<'_>) -> Result<Self, Failure> {
        let (width, height) = (fields.word()?, fields.word()?);
        // The resolution, across and down.
        fields.take(8)?;
        let black = fields.byte()? & 4 != 0;
        let grows = height == UNKNOWN_HEIGHT;
        let bitmap = Bitmap::new(width, if grows { 0 } else { height }, black, work)?;
        Ok(Self { bitmap, black, grows })
    }
}

/// The symbols of the dictionaries in `referred`, in order.
fn referred_symbols(referred: &[&Stored]) -> Vec<Rc<Bitmap>> {
    let dictionaries = referred.iter().filter_map(|stored| match stored {
        Stored::Symbols(dictionary) => Some(&dictionary.symbols),
        Stored::Patterns(_) | Stored::Region(_) | Stored::Table(_) => None,
    });
    dictionaries.flatten().cloned().collect()
}

/// The tables in `referred`, in order: each use of a stream's own table
/// takes the next.
fn referred_tables<'a>(referred: &[&'a Stored]) -> impl Iterator<Item = &'a Table> {
    referred.iter().filter_map(|stored| match stored {
        Stored::Table(table) => Some(table),
        Stored::Patterns(_) | Stored::Region(_) | Stored::Symbols(_) => None,
    })
}

/// Reads `N` places of adaptive template pixels.
fn read_places<const N: usize>(fields: &mut Fields<'_>) -> Result<[(i16, i8); N], Failure> {
    let mut places = [(0, 0); N];
    for place in &mut places {
        let [x, y] = fields.array()?;
        *place = (x.cast_signed().into(), y.cast_signed());
    }
    Ok(places)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    /// The segment `number` of `kind`, which refers to `refers_to`.
    #[expect(clippy::cast_possible_truncation, reason = "small tests")]
    fn segment(number: u8, kind: u8, refers_to: &[u8], data: &[u8]) -> Vec<u8> {
        let mut segment = vec![0, 0, 0, number, kind, (refers_to.len() as u8) << 5];
        segment.extend(refers_to);
        segment.push(1);
        segment.extend((data.len() as u32).to_be_bytes());
        segment.extend(data);
        segment
    }

    fn page(width: u8, height: u8) -> Vec<u8> {
        let mut data = vec![0; 19];
        (data[3], data[7]) = (width, height);
        segment(0, PAGE_KIND, &[], &data)
    }

    /// The data of a region of `width` by `height` at `x`, before its flags.
    fn region(width: u8, height: u8, x: u8) -> Vec<u8> {
        let mut data = vec![0; 17];
        (data[3], data[7], data[11]) = (width, height, x);
        data
    }

    fn drawn(data: &[u8], globals: Option<&[u8]>) -> Result<Vec<u8>, Failure> {
        decode(data, globals, &mut Work::unlimited()).map(|page| page.to_bytes())
    }

    #[test]
    fn test_the_standards_own_huffman_dictionary_draws_its_letter() {
        // ITU-T T.88, H.1: the first dictionary, which holds a "p".
        let symbols = [
            0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0xE9, 0xCB, 0xF4, 0x00, 0x26, 0xAF, 0x04, 0xBF,
            0xF0, 0x78, 0x2F, 0xE0, 0x00, 0x40,
        ];
        let stored = symbols::decode(Fields(&symbols), &[], &mut Work::unlimited()).unwrap();
        let [letter] = &stored.symbols[..] else { panic!("one symbol") };
        assert_eq!((letter.width, letter.height), (5, 8));
        assert_eq!(letter.to_bytes(), [0xF0, 0x88, 0x88, 0x88, 0xF0, 0x80, 0x80, 0x80]);
    }

    /// The data of a generic region at `x`, coded as MMR: one row of four
    /// white pixels and four black ones.
    fn half_black(x: u8) -> Vec<u8> {
        let mut data = region(8, 1, x);
        // Horizontal mode, 4 white, 4 black.
        data.extend([1, 0b0011_0110, 0b1100_0000]);
        data
    }

    #[test]
    fn test_a_damaged_segment_leaves_the_others_drawn() {
        let mut data = page(16, 1);
        data.extend(segment(1, 38, &[], &half_black(0)));
        // A text region cut short.
        data.extend(segment(2, 6, &[], &region(8, 1, 0)));
        data.extend(segment(3, 38, &[], &half_black(8)));
        assert_eq!(drawn(&data, None), Ok(vec![0x0F, 0x0F]));
        // With nothing drawn, the damage is told.
        let mut data = page(16, 1);
        data.extend(segment(1, 6, &[], &region(8, 1, 0)));
        assert!(matches!(drawn(&data, None), Err(Failure::Damaged(_))));
    }

    #[test]
    fn test_a_second_page_is_not_drawn_over_the_first() {
        let mut data = page(8, 1);
        data.extend(segment(1, 38, &[], &half_black(0)));
        data.extend(page(8, 1));
        data.extend(segment(2, 38, &[], &half_black(4)));
        assert_eq!(drawn(&data, None), Ok(vec![0x0F]));
    }

    #[test]
    fn test_decoding_stops_after_its_work_or_when_cancelled() {
        let mut data = page(8, 1);
        data.extend(segment(1, 38, &[], &half_black(0)));
        let mut work = Work::new(100, None);
        assert_eq!(decode(&data, None, &mut work), Err(Failure::Exhausted));
        let cancel = AtomicBool::new(true);
        let mut work = Work::new(u64::MAX, Some(&cancel));
        assert_eq!(decode(&data, None, &mut work), Err(Failure::Cancelled));
    }
}
