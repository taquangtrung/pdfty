//! Writes cross-reference sections: classic tables and streams.

use std::collections::BTreeMap;
use std::io::Write;

use miniz_oxide::deflate::compress_to_vec_zlib;

use crate::internal::core::error::Result;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, Stream};
use crate::internal::core::write::serialize::{write_indirect, write_integer, write_object};

// ========================================================================
// Constants
// ========================================================================

const FLATE_LEVEL: u8 = 6;
const TABLE_GENERATION_DIGITS: usize = 5;
const TABLE_OFFSET_DIGITS: usize = 10;
const FREE_HEAD_GENERATION: u16 = u16::MAX;
const TYPE_COMPRESSED: u64 = 2;
const TYPE_FREE: u64 = 0;
const TYPE_IN_FILE: u64 = 1;

// ========================================================================
// Data Structures
// ========================================================================

/// Which kind of cross-reference section to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum XrefStyle {
    Stream,
    Table,
}

/// Collects the entries of one cross-reference section.
#[derive(Debug, Default)]
pub(crate) struct XrefWriter {
    entries: BTreeMap<u32, Entry>,
}

#[derive(Clone, Copy, Debug)]
enum Entry {
    Compressed(CompressedRow),
    Free(u16),
    InFile(InFileRow),
}

#[derive(Clone, Copy, Debug)]
struct CompressedRow {
    index: u32,
    stream: u32,
}

#[derive(Clone, Copy, Debug)]
struct InFileRow {
    generation: u16,
    offset: u64,
}

/// A run of consecutive object numbers.
#[derive(Clone, Copy, Debug)]
struct Run {
    count: u32,
    first: u32,
}

// ========================================================================
// XrefWriter
// ========================================================================

impl XrefWriter {
    pub(crate) fn add_in_file(&mut self, number: u32, generation: u16, offset: u64) {
        self.entries.insert(number, Entry::InFile(InFileRow { generation, offset }));
    }

    pub(crate) fn add_compressed(&mut self, number: u32, stream: u32, index: u32) {
        self.entries.insert(number, Entry::Compressed(CompressedRow { index, stream }));
    }

    pub(crate) fn add_free(&mut self, number: u32, generation: u16) {
        self.entries.insert(number, Entry::Free(generation));
    }

    /// Writes the section, the trailer and `startxref`. `size` is one more
    /// than the highest object number used; `prev` is the previous section's
    /// offset for an incremental update, `None` for a new file.
    pub(crate) fn finish(
        mut self,
        out: &mut Vec<u8>,
        style: XrefStyle,
        mut trailer: Dictionary,
        size: u32,
        prev: Option<u64>,
    ) -> Result<()> {
        if prev.is_none() {
            self.add_free(0, FREE_HEAD_GENERATION);
        }
        if let Some(prev) = prev {
            trailer.insert(b"Prev", i64::try_from(prev).unwrap_or(i64::MAX));
        }
        let start = out.len() as u64;
        match style {
            XrefStyle::Table => {
                trailer.insert(b"Size", i64::from(size));
                self.write_table(out, &trailer)?;
            }
            XrefStyle::Stream => {
                // The stream takes the next number and lists itself.
                self.add_in_file(size, 0, start);
                trailer.insert(b"Size", i64::from(size) + 1);
                let stream = self.stream(trailer);
                write_indirect(out, ObjectId::new(size, 0), &Object::Stream(stream))?;
            }
        }
        writeln!(out, "startxref\n{start}\n%%EOF")?;
        Ok(())
    }

    fn runs(&self) -> Vec<Run> {
        let mut runs: Vec<Run> = Vec::new();
        for &number in self.entries.keys() {
            match runs.last_mut() {
                Some(run) if run.first + run.count == number => run.count += 1,
                Some(_) | None => runs.push(Run { count: 1, first: number }),
            }
        }
        runs
    }

    fn write_table(&self, out: &mut Vec<u8>, trailer: &Dictionary) -> Result<()> {
        out.extend_from_slice(b"xref\n");
        for run in self.runs() {
            writeln!(out, "{} {}", run.first, run.count)?;
            for number in run.first..run.first + run.count {
                // Each entry is exactly 20 bytes, ending in space and newline.
                match self.entries[&number] {
                    Entry::InFile(row) => write_table_row(out, row.offset, row.generation, b'n')?,
                    Entry::Free(generation) => write_table_row(out, 0, generation, b'f')?,
                    // A table cannot hold compressed entries; stream style is used for them.
                    Entry::Compressed(_) => write_table_row(out, 0, 0, b'f')?,
                }
            }
        }
        out.extend_from_slice(b"trailer\n");
        write_object(out, &Object::Dictionary(trailer.clone()))?;
        out.push(b'\n');
        Ok(())
    }

    fn stream(&self, mut dict: Dictionary) -> Stream {
        let fields: Vec<[u64; 3]> = self
            .entries
            .values()
            .map(|entry| match *entry {
                Entry::Compressed(row) => [TYPE_COMPRESSED, u64::from(row.stream), u64::from(row.index)],
                Entry::Free(generation) => [TYPE_FREE, 0, u64::from(generation)],
                Entry::InFile(row) => [TYPE_IN_FILE, row.offset, u64::from(row.generation)],
            })
            .collect();
        let widths = [1, byte_width(fields.iter().map(|row| row[1])), byte_width(fields.iter().map(|row| row[2]))];
        let mut data = Vec::new();
        for row in &fields {
            for (value, width) in row.iter().zip(widths) {
                data.extend_from_slice(&value.to_be_bytes()[8 - width..]);
            }
        }
        let runs = self.runs();
        let index = runs.iter().flat_map(|run| [Object::from(i64::from(run.first)), i64::from(run.count).into()]);
        dict.insert(b"Type", Name::from(b"XRef"));
        dict.insert(
            b"W",
            Object::Array(widths.iter().map(|&width| Object::from(i64::try_from(width).unwrap_or(0))).collect()),
        );
        dict.insert(b"Index", Object::Array(index.collect()));
        dict.insert(b"Filter", Name::from(b"FlateDecode"));
        Stream::new(dict, compress_to_vec_zlib(&data, FLATE_LEVEL))
    }
}

/// The bytes needed to hold the largest of `values`, at least one.
/// One 20-byte table row: `oooooooooo ggggg n` and a space-newline end.
fn write_table_row(out: &mut impl Write, offset: u64, generation: u16, kind: u8) -> std::io::Result<()> {
    write_integer(out, i64::try_from(offset).unwrap_or(i64::MAX), TABLE_OFFSET_DIGITS)?;
    out.write_all(b" ")?;
    write_integer(out, i64::from(generation), TABLE_GENERATION_DIGITS)?;
    out.write_all(&[b' ', kind, b' ', b'\n'])
}

fn byte_width(values: impl Iterator<Item = u64>) -> usize {
    let max = values.max().unwrap_or(0);
    usize::try_from(u64::BITS - max.leading_zeros()).unwrap_or(8).div_ceil(8).max(1)
}
