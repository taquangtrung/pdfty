//! Whatever parses as operators writes back as the same operators.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pdfty::Limits;
use pdfty::ops::{OpReader, write_ops};
use pdfty_fuzz::{is_same_op, read_ops};

fuzz_target!(|data: &[u8]| {
    let limits = Limits::default().with_max_depth(32);
    let ops = read_ops(data, &limits);
    let written = write_ops(&ops);
    let mut again = OpReader::new(&written, &limits);
    for op in &ops {
        match again.next() {
            Some(Ok(read)) => assert!(
                is_same_op(&read, op),
                "written as {:?}: read {:?}, wrote {:?}",
                String::from_utf8_lossy(&written),
                read,
                op
            ),
            _ => panic!("the written operators ended early: {:?}", String::from_utf8_lossy(&written)),
        }
    }
    assert!(again.next().is_none(), "more operators than were written");
});
