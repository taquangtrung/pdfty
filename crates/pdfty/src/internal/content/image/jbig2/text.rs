//! Text regions (ITU-T T.88, 6.4): symbols placed along strips.

use std::rc::Rc;

use super::super::bits::BitReader;
use super::super::mq::{Context, MqDecoder};
use super::super::work::{Failure, Fields, Work};
use super::bitmap::{Bitmap, Operator};
use super::huffman::Table;
use super::integers::{IntegerContexts, SymbolContexts};
use super::refinement::{Reference, Refinement};
use super::{RegionInfo, Stored, referred_symbols, referred_tables};

// ========================================================================
// Constants
// ========================================================================

/// How many codes write the lengths of the symbol numbers' codes: one a
/// length up to 31, and three that repeat one.
const RUN_CODES: usize = 35;

/// The work of placing one symbol, beside drawing it.
const INSTANCE_WORK: u64 = 16;

// ========================================================================
// Data Structures
// ========================================================================

/// How the symbols of a region are placed.
#[derive(Clone, Copy, Debug)]
pub(super) struct Layout {
    /// Whether symbols hang from their bottom edge, or else their top.
    pub(super) from_bottom: bool,
    /// Whether symbols are placed by their right edge, or else their left.
    pub(super) from_right: bool,
    /// How many symbols there are.
    pub(super) instances: u32,
    pub(super) operator: Operator,
    /// Added to the distance between symbols.
    pub(super) spacing: i64,
    /// A strip is two to this power pixels across.
    pub(super) strip_bits: u32,
    /// Whether strips run from top to bottom.
    pub(super) transposed: bool,
}

/// The contexts of the integers that place symbols.
#[derive(Debug)]
pub(super) struct TextContexts {
    pub(super) distance: IntegerContexts,
    pub(super) first: IntegerContexts,
    pub(super) is_refined: IntegerContexts,
    pub(super) refined_height: IntegerContexts,
    pub(super) refined_width: IntegerContexts,
    pub(super) refined_x: IntegerContexts,
    pub(super) refined_y: IntegerContexts,
    pub(super) strip: IntegerContexts,
    pub(super) symbol: SymbolContexts,
    pub(super) within_strip: IntegerContexts,
}

/// The tables of the integers that place symbols.
#[derive(Clone, Copy, Debug)]
pub(super) struct TextTables<'a> {
    pub(super) distance: &'a Table,
    pub(super) first: &'a Table,
    pub(super) refined_height: &'a Table,
    pub(super) refined_len: &'a Table,
    pub(super) refined_width: &'a Table,
    pub(super) refined_x: &'a Table,
    pub(super) refined_y: &'a Table,
    pub(super) strip: &'a Table,
    pub(super) symbol: &'a Table,
}

/// How a region's symbols and places are coded.
pub(super) enum TextCoding<'c, 'a> {
    Arithmetic(&'c mut MqDecoder<'a>, &'c mut TextContexts),
    Huffman(&'c mut BitReader<'a>, TextTables<'c>),
}

/// How symbols are refined where a region says so.
pub(super) struct Refining<'c> {
    pub(super) contexts: &'c mut [Context],
    pub(super) refinement: Refinement,
}

/// Which integer to read.
#[derive(Clone, Copy)]
enum Integer {
    Distance,
    First,
    RefinedHeight,
    RefinedWidth,
    RefinedX,
    RefinedY,
    Strip,
}

// ========================================================================
// TextContexts
// ========================================================================

impl TextContexts {
    /// Contexts for symbol numbers of `bits` bits.
    pub(super) fn new(bits: u32) -> Self {
        Self {
            distance: IntegerContexts::default(),
            first: IntegerContexts::default(),
            is_refined: IntegerContexts::default(),
            refined_height: IntegerContexts::default(),
            refined_width: IntegerContexts::default(),
            refined_x: IntegerContexts::default(),
            refined_y: IntegerContexts::default(),
            strip: IntegerContexts::default(),
            symbol: SymbolContexts::new(bits),
            within_strip: IntegerContexts::default(),
        }
    }
}

// ========================================================================
// TextCoding
// ========================================================================

impl TextCoding<'_, '_> {
    /// The next integer, or `None` for the out-of-band value.
    fn optional(&mut self, integer: Integer) -> Result<Option<i64>, Failure> {
        match self {
            Self::Arithmetic(coded, contexts) => {
                let contexts = match integer {
                    Integer::Distance => &mut contexts.distance,
                    Integer::First => &mut contexts.first,
                    Integer::RefinedHeight => &mut contexts.refined_height,
                    Integer::RefinedWidth => &mut contexts.refined_width,
                    Integer::RefinedX => &mut contexts.refined_x,
                    Integer::RefinedY => &mut contexts.refined_y,
                    Integer::Strip => &mut contexts.strip,
                };
                Ok(contexts.decode(coded))
            }
            Self::Huffman(bits, tables) => {
                let table = match integer {
                    Integer::Distance => tables.distance,
                    Integer::First => tables.first,
                    Integer::RefinedHeight => tables.refined_height,
                    Integer::RefinedWidth => tables.refined_width,
                    Integer::RefinedX => tables.refined_x,
                    Integer::RefinedY => tables.refined_y,
                    Integer::Strip => tables.strip,
                };
                table.decode(bits)
            }
        }
    }

    fn integer(&mut self, integer: Integer) -> Result<i64, Failure> {
        self.optional(integer)?.ok_or(Failure::Damaged("a list ends where a number should be"))
    }

    /// Where in its strip, of two to the power `strip_bits` pixels, the
    /// next symbol lies.
    fn within_strip(&mut self, strip_bits: u32) -> Result<i64, Failure> {
        match self {
            _ if strip_bits == 0 => Ok(0),
            Self::Arithmetic(coded, contexts) => {
                contexts.within_strip.decode(coded).ok_or(Failure::Damaged("a symbol lies nowhere"))
            }
            Self::Huffman(bits, _) => Ok(bits.read(strip_bits).into()),
        }
    }

    fn symbol(&mut self) -> Result<usize, Failure> {
        match self {
            Self::Arithmetic(coded, contexts) => Ok(contexts.symbol.decode(coded)),
            Self::Huffman(bits, tables) => {
                let number = tables.symbol.decode(bits)?.and_then(|number| usize::try_from(number).ok());
                number.ok_or(Failure::Damaged("a bad symbol number"))
            }
        }
    }

    fn is_refined(&mut self) -> bool {
        match self {
            Self::Arithmetic(coded, contexts) => contexts.is_refined.decode(coded) == Some(1),
            Self::Huffman(bits, _) => bits.read(1) == 1,
        }
    }

    /// Decodes a refinement of `size` that lies in the data here.
    fn refine(
        &mut self,
        size: [u32; 2],
        reference: Reference<'_>,
        refining: &mut Refining<'_>,
        work: &mut Work<'_>,
    ) -> Result<Bitmap, Failure> {
        let Refining { contexts, refinement } = refining;
        match self {
            Self::Arithmetic(coded, _) => refinement.decode(size, reference, coded, contexts, work),
            Self::Huffman(bits, tables) => {
                let len = tables.refined_len.decode(bits)?.and_then(|len| usize::try_from(len).ok());
                let len = len.ok_or(Failure::Damaged("a refinement of no length"))?;
                bits.align();
                let data = bits.rest().get(..len).ok_or(Failure::Damaged("a refinement is cut short"))?;
                bits.skip_bytes(len);
                refinement.decode(size, reference, &mut MqDecoder::new(data), contexts, work)
            }
        }
    }

    /// Reads what ends a strip, if it comes next.
    fn skip_strip_end(&mut self) {
        match self {
            Self::Arithmetic(coded, contexts) => {
                let before = (coded.clone(), contexts.distance.clone());
                if contexts.distance.decode(coded).is_some() {
                    (**coded, contexts.distance) = before;
                }
            }
            Self::Huffman(bits, tables) => {
                let mut ahead = bits.clone();
                if let Ok(None) = tables.distance.decode(&mut ahead) {
                    **bits = ahead;
                }
            }
        }
    }

    /// Reads how the symbol `symbol` is refined, and refines it.
    pub(super) fn refined_symbol(
        &mut self,
        symbol: &Bitmap,
        refining: &mut Refining<'_>,
        work: &mut Work<'_>,
    ) -> Result<Bitmap, Failure> {
        let (wider, higher) = (self.integer(Integer::RefinedWidth)?, self.integer(Integer::RefinedHeight)?);
        let (x, y) = (self.integer(Integer::RefinedX)?, self.integer(Integer::RefinedY)?);
        let side = |side: u32, more: i64| u32::try_from(i64::from(side) + more);
        let (Ok(width), Ok(height)) = (side(symbol.width, wider), side(symbol.height, higher)) else {
            return Err(Failure::Damaged("a symbol refined to no size"));
        };
        let reference = Reference { bitmap: symbol, x: (wider >> 1) + x, y: (higher >> 1) + y };
        self.refine([width, height], reference, refining, work)
    }

    /// Reads one symbol's number and refinement, as a dictionary has it for
    /// a symbol made from another.
    pub(super) fn single(
        &mut self,
        symbols: &[Rc<Bitmap>],
        size: [u32; 2],
        refining: &mut Refining<'_>,
        work: &mut Work<'_>,
    ) -> Result<Bitmap, Failure> {
        let symbol = self.symbol()?;
        let (x, y) = (self.integer(Integer::RefinedX)?, self.integer(Integer::RefinedY)?);
        let bitmap = symbols.get(symbol).ok_or(Failure::Damaged("a symbol that is not there"))?;
        self.refine(size, Reference { bitmap, x, y }, refining, work)
    }
}

// ========================================================================
// Layout
// ========================================================================

impl Layout {
    /// Draws the region's symbols on `region`.
    pub(super) fn draw(
        &self,
        region: &mut Bitmap,
        symbols: &[Rc<Bitmap>],
        coding: &mut TextCoding<'_, '_>,
        mut refining: Option<&mut Refining<'_>>,
        work: &mut Work<'_>,
    ) -> Result<(), Failure> {
        let mut strip = -(coding.integer(Integer::Strip)? << self.strip_bits);
        let (mut strip_start, mut drawn) = (0, 0);
        while drawn < self.instances {
            work.spend(INSTANCE_WORK)?;
            strip += coding.integer(Integer::Strip)? << self.strip_bits;
            strip_start += coding.integer(Integer::First)?;
            let mut along = strip_start;
            loop {
                work.spend(INSTANCE_WORK)?;
                let across = strip + coding.within_strip(self.strip_bits)?;
                let number = coding.symbol()?;
                let is_refined = refining.is_some() && coding.is_refined();
                // A symbol that is not there, as when the globals were lost,
                // leaves a gap, and those after it can still be read.
                let symbol = symbols.get(number);
                if let Some(refining) = refining.as_deref_mut().filter(|_| is_refined) {
                    let symbol = symbol.ok_or(Failure::Damaged("a symbol that is not there"))?;
                    let refined = coding.refined_symbol(symbol, refining, work)?;
                    self.place(region, &refined, &mut along, across, work)?;
                } else if let Some(symbol) = symbol {
                    self.place(region, symbol, &mut along, across, work)?;
                }
                drawn += 1;
                if drawn == self.instances {
                    // Some encoders leave the last strip open.
                    coding.skip_strip_end();
                    break;
                }
                let Some(distance) = coding.optional(Integer::Distance)? else { break };
                along += distance + self.spacing;
            }
        }
        Ok(())
    }

    /// Draws `symbol` at `along` its strip, and moves `along` past it.
    fn place(
        &self,
        region: &mut Bitmap,
        symbol: &Bitmap,
        along: &mut i64,
        across: i64,
        work: &mut Work<'_>,
    ) -> Result<(), Failure> {
        let (right, bottom) = (i64::from(symbol.width) - 1, i64::from(symbol.height) - 1);
        let (step, is_placed_by_end) =
            if self.transposed { (bottom, self.from_bottom) } else { (right, self.from_right) };
        if is_placed_by_end {
            *along += step;
        }
        let (x, y) = if self.transposed { (across, *along) } else { (*along, across) };
        let x = if self.from_right { x - right } else { x };
        let y = if self.from_bottom { y - bottom } else { y };
        region.draw(symbol, x, y, self.operator, work)?;
        if !is_placed_by_end {
            *along += step;
        }
        Ok(())
    }
}

// ========================================================================
// Segments
// ========================================================================

/// The bits a symbol's number takes among `count`.
pub(super) fn symbol_bits(count: usize) -> u32 {
    count.next_power_of_two().trailing_zeros()
}

/// Decodes the data of a text region segment after its `info`.
pub(super) fn decode_segment(
    mut fields: Fields<'_>,
    info: RegionInfo,
    referred: &[&Stored],
    work: &mut Work<'_>,
) -> Result<Bitmap, Failure> {
    let flags = fields.half()?;
    let is_huffman = flags & 1 != 0;
    let is_refined = flags & 2 != 0;
    let table_flags = if is_huffman { fields.half()? } else { 0 };
    let refinement = if is_refined { Some(Refinement::read(flags >> 15, &mut fields)?) } else { None };
    let layout = Layout {
        from_bottom: flags >> 4 & 1 == 0,
        from_right: flags >> 5 & 1 == 1,
        instances: fields.word()?,
        operator: Operator::from_bits((flags >> 7 & 3) as u8),
        // Five bits with a sign.
        spacing: i64::from((flags << 1).cast_signed() >> 11),
        strip_bits: (flags >> 2 & 3).into(),
        transposed: flags & 0x40 != 0,
    };
    let symbols = referred_symbols(referred);
    let mut region = Bitmap::new(info.width, info.height, flags & 0x200 != 0, work)?;
    let mut contexts = if is_refined { Refinement::contexts() } else { Vec::new() };
    let mut refining = refinement.map(|refinement| Refining { contexts: &mut contexts, refinement });
    let drawn = if is_huffman {
        let mut bits = BitReader::new(fields.0);
        let numbers = read_symbol_codes(symbols.len(), &mut bits)?;
        let mut own = referred_tables(referred);
        // Each field of the flags names a standard table, or the next of
        // the stream's own.
        let mut table = |shift: u32, mask: u16, standard: [usize; 3]| match table_flags >> shift & mask {
            number if number == mask => own.next().ok_or(Failure::Damaged("a table that is not there")),
            number => Ok(Table::standard(standard[usize::from(number)])),
        };
        let tables = TextTables {
            first: table(0, 3, [6, 7, 7])?,
            distance: table(2, 3, [8, 9, 10])?,
            strip: table(4, 3, [11, 12, 13])?,
            refined_width: table(6, 3, [14, 15, 15])?,
            refined_height: table(8, 3, [14, 15, 15])?,
            refined_x: table(10, 3, [14, 15, 15])?,
            refined_y: table(12, 3, [14, 15, 15])?,
            refined_len: table(14, 1, [1, 1, 1])?,
            symbol: &numbers,
        };
        let mut coding = TextCoding::Huffman(&mut bits, tables);
        layout.draw(&mut region, &symbols, &mut coding, refining.as_mut(), work)
    } else {
        let mut coded = MqDecoder::new(fields.0);
        let mut contexts = TextContexts::new(symbol_bits(symbols.len()));
        let mut coding = TextCoding::Arithmetic(&mut coded, &mut contexts);
        layout.draw(&mut region, &symbols, &mut coding, refining.as_mut(), work)
    };
    match drawn {
        // What was drawn before the damage is worth keeping.
        Ok(()) | Err(Failure::Damaged(_)) => Ok(region),
        Err(failure @ (Failure::Cancelled | Failure::Exhausted)) => Err(failure),
    }
}

/// Reads the codes of `count` symbols' numbers: their lengths, themselves
/// coded.
fn read_symbol_codes(count: usize, bits: &mut BitReader<'_>) -> Result<Table, Failure> {
    let runs: Vec<u32> = (0..RUN_CODES).map(|_| bits.read(4)).collect();
    let runs = Table::from_lengths(runs.into_iter());
    let mut lengths: Vec<u32> = Vec::new();
    while lengths.len() < count {
        let (length, times) = match runs.decode(bits)?.unwrap_or_default() {
            32 => (*lengths.last().ok_or(Failure::Damaged("no length to repeat"))?, bits.read(2) + 3),
            33 => (0, bits.read(3) + 3),
            34 => (0, bits.read(7) + 11),
            length => (u32::try_from(length).unwrap_or(0), 1),
        };
        lengths.extend((0..times).map(|_| length));
    }
    lengths.truncate(count);
    bits.align();
    Ok(Table::from_lengths(lengths.into_iter()))
}
