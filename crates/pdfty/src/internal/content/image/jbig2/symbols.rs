//! Symbol dictionaries (ITU-T T.88, 6.5): the bitmaps text regions draw.

use std::rc::Rc;

use super::super::bits::BitReader;
use super::super::mq::{Context, MqDecoder};
use super::super::work::{Failure, Fields, Work};
use super::bitmap::{Bitmap, Operator};
use super::generic::{Generic, decode_mmr};
use super::huffman::Table;
use super::integers::IntegerContexts;
use super::refinement::Refinement;
use super::text::{Layout, Refining, TextCoding, TextContexts, TextTables, symbol_bits};
use super::{Stored, referred_symbols, referred_tables};

// ========================================================================
// Constants
// ========================================================================

/// The work of one symbol, beside decoding it: its memory, mostly.
const SYMBOL_WORK: u64 = 64;

/// The work of reading one run of the symbols given.
const RUN_WORK: u64 = 16;

// ========================================================================
// Data Structures
// ========================================================================

#[derive(Debug)]
pub(super) struct SymbolDictionary {
    /// The contexts its bitmaps left, for a dictionary that goes on from
    /// them, if it keeps them.
    contexts: Option<BitmapContexts>,
    pub(super) symbols: Vec<Rc<Bitmap>>,
}

/// The contexts of generic regions and of refinements.
#[derive(Clone, Debug)]
struct BitmapContexts {
    generic: Vec<Context>,
    refined: Vec<Context>,
}

/// What a dictionary's segment says of how it is coded.
struct Settings<'a> {
    generic: Generic<'a>,
    /// How many of its symbols, and of those it refers to, it gives.
    exported: usize,
    new_symbols: usize,
    /// How its symbols are made from others, if they are.
    refinement: Option<Refinement>,
}

/// The tables of a dictionary's integers.
struct Tables<'a> {
    bitmap_len: &'a Table,
    height: &'a Table,
    instances: &'a Table,
    width: &'a Table,
}

/// The contexts of a dictionary's integers.
#[derive(Default)]
struct Contexts {
    exported: IntegerContexts,
    height: IntegerContexts,
    instances: IntegerContexts,
    width: IntegerContexts,
}

// ========================================================================
// Decoding
// ========================================================================

/// Decodes the data of a symbol dictionary segment.
pub(super) fn decode(
    mut fields: Fields<'_>,
    referred: &[&Stored],
    work: &mut Work<'_>,
) -> Result<SymbolDictionary, Failure> {
    let flags = fields.half()?;
    let is_huffman = flags & 1 != 0;
    let template = (flags >> 10 & 3) as u8;
    let generic = if is_huffman { Generic::new(template, &[]) } else { Generic::read(template, &mut fields)? };
    let refinement = if flags & 2 != 0 { Some(Refinement::read(flags >> 12 & 1, &mut fields)?) } else { None };
    let (exported, new_symbols) = (fields.word()? as usize, fields.word()? as usize);
    let settings = Settings { generic, exported, new_symbols, refinement };
    let kept = referred.iter().rev().find_map(|stored| match stored {
        Stored::Symbols(dictionary) => dictionary.contexts.clone(),
        Stored::Patterns(_) | Stored::Region(_) | Stored::Table(_) => None,
    });
    let mut contexts = kept.filter(|_| flags & 0x100 != 0).unwrap_or_else(|| BitmapContexts {
        generic: settings.generic.contexts(),
        refined: if refinement.is_some() { Refinement::contexts() } else { Vec::new() },
    });
    // A dictionary of another template has contexts of another size.
    contexts.generic.resize(settings.generic.contexts().len(), Context::default());
    contexts.refined.resize(Refinement::contexts().len(), Context::default());
    let mut symbols = referred_symbols(referred);
    work.spend(symbols.len() as u64)?;
    let referred_count = symbols.len();
    let exports = if is_huffman {
        let mut own = referred_tables(referred);
        let mut table = |shift: u32, mask: u16, standard: [usize; 3]| match flags >> shift & mask {
            number if number == mask => own.next().ok_or(Failure::Damaged("a table that is not there")),
            number => Ok(Table::standard(standard[usize::from(number)])),
        };
        let tables = Tables {
            height: table(2, 3, [4, 5, 5])?,
            width: table(4, 3, [2, 3, 3])?,
            bitmap_len: table(6, 1, [1, 1, 1])?,
            instances: table(7, 1, [1, 1, 1])?,
        };
        let mut bits = BitReader::new(fields.0);
        settings.decode_huffman(&mut symbols, &mut bits, &tables, &mut contexts, work)?;
        let mut run = || Table::standard(1).decode(&mut bits);
        settings.exports(symbols.len(), &mut run, work)?
    } else {
        let mut coded = MqDecoder::new(fields.0);
        let mut integers = Contexts::default();
        settings.decode_arithmetic(&mut symbols, &mut coded, &mut integers, &mut contexts, work)?;
        let mut run = || Ok(integers.exported.decode(&mut coded));
        settings.exports(symbols.len(), &mut run, work)?
    };
    let symbols = match exports {
        Some(exports) => {
            symbols.into_iter().zip(exports).filter(|(_, is_given)| *is_given).map(|(symbol, _)| symbol).collect()
        }
        // With no sense in what it gives, the dictionary's own are likeliest.
        None => symbols.split_off(referred_count),
    };
    Ok(SymbolDictionary { contexts: (flags & 0x200 != 0).then_some(contexts), symbols })
}

impl Settings<'_> {
    /// Which of `count` symbols the dictionary gives: runs of those it does
    /// not and does, in turn. `None` if the runs do not add up.
    fn exports(
        &self,
        count: usize,
        run: &mut impl FnMut() -> Result<Option<i64>, Failure>,
        work: &mut Work<'_>,
    ) -> Result<Option<Vec<bool>>, Failure> {
        let mut exports = Vec::with_capacity(count);
        let mut is_given = false;
        while exports.len() < count {
            work.spend(RUN_WORK)?;
            let len = run().ok().flatten().and_then(|len| usize::try_from(len).ok());
            let Some(len) = len.filter(|&len| len <= count - exports.len()) else { return Ok(None) };
            exports.resize(exports.len() + len, is_given);
            is_given = !is_given;
        }
        Ok((exports.iter().filter(|&&is_given| is_given).count() == self.exported).then_some(exports))
    }

    /// Decodes the new symbols, after those in `symbols`, by classes of one
    /// height.
    fn decode_arithmetic(
        &self,
        symbols: &mut Vec<Rc<Bitmap>>,
        coded: &mut MqDecoder<'_>,
        integers: &mut Contexts,
        contexts: &mut BitmapContexts,
        work: &mut Work<'_>,
    ) -> Result<(), Failure> {
        let total = symbols.len().saturating_add(self.new_symbols);
        // Every symbol there will be costs work, so the contexts of their
        // numbers must too.
        let bits = if self.refinement.is_some() { symbol_bits(total) } else { 0 };
        work.spend(1_u64.checked_shl(bits).unwrap_or(u64::MAX))?;
        let mut text = TextContexts::new(bits);
        let mut height = 0;
        while symbols.len() < total {
            work.spend(SYMBOL_WORK)?;
            height += integers.height.decode(coded).ok_or(Failure::Damaged("a class of no height"))?;
            let mut width = 0;
            loop {
                work.spend(SYMBOL_WORK)?;
                let before = (coded.clone(), integers.width.clone());
                let Some(wider) = integers.width.decode(coded) else { break };
                if symbols.len() == total {
                    // Some encoders leave the last class open.
                    (*coded, integers.width) = before;
                    break;
                }
                width += wider;
                let size = symbol_size(width, height)?;
                let symbol = if let Some(refinement) = self.refinement {
                    let instances = integers.instances.decode(coded).unwrap_or(0);
                    let mut coding = TextCoding::Arithmetic(coded, &mut text);
                    let mut refining = Refining { contexts: &mut contexts.refined, refinement };
                    aggregate(symbols, size, instances, &mut coding, &mut refining, work)?
                } else {
                    self.generic.decode(size, coded, &mut contexts.generic, work)?
                };
                symbols.push(Rc::new(symbol));
            }
        }
        Ok(())
    }

    /// As [`Self::decode_arithmetic`], for Huffman coding, which has each
    /// class's bitmaps side by side in one, unless they are refined.
    fn decode_huffman(
        &self,
        symbols: &mut Vec<Rc<Bitmap>>,
        bits: &mut BitReader<'_>,
        tables: &Tables<'_>,
        contexts: &mut BitmapContexts,
        work: &mut Work<'_>,
    ) -> Result<(), Failure> {
        let total = symbols.len().saturating_add(self.new_symbols);
        let numbers = if self.refinement.is_some() {
            work.spend(total as u64)?;
            // Each number is written as it is, in one bit at least.
            Table::from_lengths((0..total).map(|_| symbol_bits(total).max(1)))
        } else {
            Table::from_lengths([].into_iter())
        };
        let text = TextTables {
            distance: Table::standard(8),
            first: Table::standard(6),
            refined_height: Table::standard(15),
            refined_len: Table::standard(1),
            refined_width: Table::standard(15),
            refined_x: Table::standard(15),
            refined_y: Table::standard(15),
            strip: Table::standard(11),
            symbol: &numbers,
        };
        let mut height = 0;
        while symbols.len() < total {
            work.spend(SYMBOL_WORK)?;
            height += tables.height.decode(bits)?.ok_or(Failure::Damaged("a class of no height"))?;
            let mut width = 0;
            let mut widths = Vec::new();
            loop {
                work.spend(SYMBOL_WORK)?;
                let mut ahead = bits.clone();
                let is_last = symbols.len() + widths.len() == total;
                let wider = match tables.width.decode(&mut ahead) {
                    // Some encoders leave the last class open.
                    Ok(Some(_)) | Err(_) if is_last => break,
                    wider => wider?,
                };
                *bits = ahead;
                let Some(wider) = wider else { break };
                width += wider;
                let size = symbol_size(width, height)?;
                if let Some(refinement) = self.refinement {
                    let instances = tables.instances.decode(bits)?.unwrap_or(0);
                    let mut coding = TextCoding::Huffman(bits, text);
                    let mut refining = Refining { contexts: &mut contexts.refined, refinement };
                    let symbol = aggregate(symbols, size, instances, &mut coding, &mut refining, work)?;
                    symbols.push(Rc::new(symbol));
                } else {
                    widths.push(size[0]);
                }
            }
            if self.refinement.is_none() {
                let class = decode_class(&widths, symbol_size(0, height)?[1], bits, tables, work)?;
                let mut x = 0;
                for width in widths {
                    symbols.push(Rc::new(class.columns(x, width, work)?));
                    x += width;
                }
            }
        }
        Ok(())
    }
}

/// Decodes the bitmap that holds a class's symbols, `widths` wide, side by
/// side.
fn decode_class(
    widths: &[u32],
    height: u32,
    bits: &mut BitReader<'_>,
    tables: &Tables<'_>,
    work: &mut Work<'_>,
) -> Result<Bitmap, Failure> {
    let width = widths.iter().try_fold(0_u32, |total, &width| total.checked_add(width)).ok_or(Failure::Exhausted)?;
    let len = tables.bitmap_len.decode(bits)?.and_then(|len| usize::try_from(len).ok());
    let len = len.ok_or(Failure::Damaged("a class of no length"))?;
    bits.align();
    if len > 0 {
        let data = bits.rest();
        let (class, _) = decode_mmr([width, height], &data[..len.min(data.len())], work)?;
        bits.skip_bytes(len);
        return Ok(class);
    }
    // No length means that the bitmap is not compressed.
    let row_len = width.div_ceil(u8::BITS) as usize;
    let mut class = Bitmap::new(width, height, false, work)?;
    if row_len > 0 {
        for (y, row) in (0..height).zip(bits.rest().chunks(row_len)) {
            class.set_row_bytes(y, row);
        }
    }
    bits.skip_bytes(row_len.saturating_mul(height as usize));
    Ok(class)
}

/// Decodes a symbol made from `instances` others: one refined, or several
/// drawn as text.
fn aggregate(
    symbols: &[Rc<Bitmap>],
    size: [u32; 2],
    instances: i64,
    coding: &mut TextCoding<'_, '_>,
    refining: &mut Refining<'_>,
    work: &mut Work<'_>,
) -> Result<Bitmap, Failure> {
    if instances == 1 {
        return coding.single(symbols, size, refining, work);
    }
    let layout = Layout {
        from_bottom: false,
        from_right: false,
        instances: u32::try_from(instances).map_err(|_| Failure::Damaged("a symbol made of too many"))?,
        operator: Operator::Or,
        spacing: 0,
        strip_bits: 0,
        transposed: false,
    };
    let mut symbol = Bitmap::new(size[0], size[1], false, work)?;
    layout.draw(&mut symbol, symbols, coding, Some(refining), work)?;
    Ok(symbol)
}

/// A symbol's size, if it is one.
fn symbol_size(width: i64, height: i64) -> Result<[u32; 2], Failure> {
    match (u32::try_from(width), u32::try_from(height)) {
        (Ok(width), Ok(height)) => Ok([width, height]),
        (Ok(_) | Err(_), Ok(_) | Err(_)) => Err(Failure::Damaged("a symbol of no size")),
    }
}
