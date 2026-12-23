//! The operators' round trip: read, written, and read again.

use pdfty::ops::{Op, OpReader};
use pdfty::{Dictionary, Limits, Name, Object};

// ========================================================================
// Functions
// ========================================================================

/// Every operator that parses from `data`.
#[must_use]
pub fn read_ops(data: &[u8], limits: &Limits) -> Vec<Op> {
    let mut reader = OpReader::new(data, limits);
    let mut ops = Vec::new();
    while let Some(Ok(op)) = reader.next() {
        ops.push(op);
    }
    ops
}

/// Whether `read`, the written form of `written` parsed again, is the same
/// operator. The writer states an inline image's length with `/L` where
/// the reader could end its data in the wrong place, so `/L` and `/Length`
/// are left out of the dictionaries compared; the data must be the same.
pub fn is_same_op(read: &Op, written: &Op) -> bool {
    let (Op::InlineImage(read), Op::InlineImage(written)) = (read, written) else {
        return read == written;
    };
    let without_length = |dict: &Dictionary| -> Vec<(Name, Object)> {
        dict.iter()
            .filter(|(key, _)| !matches!(key.as_bytes(), b"L" | b"Length"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    };
    without_length(&read.dict) == without_length(&written.dict) && read.data == written.data
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pdfty::ops::write_ops;

    use super::*;
    use crate::limits;

    #[test]
    fn test_short_inline_image_reads_back_whole() {
        // Two rows of three bytes make six, but the data is five: written
        // without `/L`, the reader would take the separator before `EI` too.
        let ops = read_ops(b"BI /W 2 /H 2 /CS /G /BPC 9 ID \\001\\", &limits());
        let [Op::InlineImage(image)] = ops.as_slice() else { panic!("{ops:?}") };
        assert_eq!(&image.data[..], &b"\\001\\"[..]);
        let reread = read_ops(&write_ops(&ops), &limits());
        let [Op::InlineImage(reread_image)] = reread.as_slice() else { panic!("{reread:?}") };
        assert_eq!(reread_image.data, image.data);
        assert!(is_same_op(&reread[0], &ops[0]));
        // A byte changed or lost is still a difference.
        for data in [&b"\\002\\"[..], &b"\\001"[..]] {
            let mut damaged = ops.clone();
            let [Op::InlineImage(image)] = damaged.as_mut_slice() else { panic!("a clone keeps its operators") };
            image.data = Bytes::copy_from_slice(data);
            assert!(!is_same_op(&reread[0], &damaged[0]), "{data:?}");
        }
    }

    #[test]
    fn test_inline_image_longer_than_its_size_reads_back_whole() {
        // Four bytes of pixels, then one more: with no `EI` to find, the
        // reader takes all five; written without `/L`, the reader would
        // trust the size and stop after four.
        let ops = read_ops(b"BI /W 2 /H 2 /CS /G /BPC 8 ID \\00\0\0", &limits());
        let [Op::InlineImage(image)] = ops.as_slice() else { panic!("{ops:?}") };
        assert_eq!(&image.data[..], &b"\\00\0\0"[..]);
        let reread = read_ops(&write_ops(&ops), &limits());
        let [Op::InlineImage(reread_image)] = reread.as_slice() else { panic!("{reread:?}") };
        assert_eq!(reread_image.data, image.data);
        assert!(is_same_op(&reread[0], &ops[0]));
    }
}
