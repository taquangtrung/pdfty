//! Opening a 1,000-page file and loading its first page reads under 5% of it.

use std::sync::atomic::Ordering;

use bytes::Bytes;
use pdfty::model::{page, pages};
use pdfty::write::{SaveMode, SaveOptions, save};
use pdfty::{CountingSource, Limits, OpenOptions, Store};
use pdfty::{Dictionary, Name, Object, ObjectId, Stream};

const PAGES: usize = 1000;
const FANOUT: usize = 10;
const CONTENT_LEN: usize = 2000;
const MAX_SHARE: f64 = 0.05;

fn dict(entries: Vec<(&[u8], Object)>) -> Object {
    Object::Dictionary(entries.into_iter().map(|(key, value)| (Name::from(key), value)).collect())
}

/// A 1,000-page file with a three-level page tree of ten kids per node.
fn thousand_page_pdf() -> Bytes {
    let mut store = Store::new(Limits::default());
    let root = store.catalog().unwrap().as_dict().unwrap().get(b"Pages").and_then(Object::as_reference).unwrap();
    let mut level: Vec<ObjectId> = (0..PAGES)
        .map(|index| {
            let text = format!("BT /F1 12 Tf 72 720 Td (Page {index}) Tj ET\n").repeat(CONTENT_LEN / 40);
            let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), text.into_bytes())));
            store.insert(dict(vec![
                (b"Type", Object::Name(Name::from(b"Page"))),
                (b"MediaBox", Object::Array([0, 0, 612, 792].map(Object::Integer).to_vec())),
                (b"Contents", Object::Reference(contents)),
            ]))
        })
        .collect();
    let mut counts = vec![1_i64; PAGES];
    while level.len() > FANOUT {
        let mut parents = Vec::new();
        let mut parent_counts = Vec::new();
        for (chunk, chunk_counts) in level.chunks(FANOUT).zip(counts.chunks(FANOUT)) {
            let count: i64 = chunk_counts.iter().sum();
            parents.push(store.insert(dict(vec![
                (b"Type", Object::Name(Name::from(b"Pages"))),
                (b"Kids", Object::Array(chunk.iter().copied().map(Object::Reference).collect())),
                (b"Count", Object::Integer(count)),
            ])));
            parent_counts.push(count);
        }
        level = parents;
        counts = parent_counts;
    }
    store.update(
        root,
        dict(vec![
            (b"Type", Object::Name(Name::from(b"Pages"))),
            (b"Kids", Object::Array(level.iter().copied().map(Object::Reference).collect())),
            (b"Count", Object::Integer(i64::try_from(PAGES).unwrap())),
        ]),
    );
    Bytes::from(save(&store, SaveMode::FullRewrite, &SaveOptions::default()).unwrap())
}

#[test]
fn test_first_page_reads_under_five_percent() {
    let data = thousand_page_pdf();
    let size = data.len();
    let source = CountingSource::new(data);
    let counter = source.counter();
    let store = Store::open(source, OpenOptions::default()).unwrap();
    let first = page(&store, 0).unwrap().unwrap();
    let contents = store.resolve(first.dict.get(b"Contents").unwrap()).unwrap();
    assert!(contents.as_stream().unwrap().data.starts_with(b"BT /F1 12 Tf 72 720 Td (Page 0)"));
    let read = counter.load(Ordering::Relaxed);
    #[expect(clippy::cast_precision_loss, reason = "a share of a file size")]
    let share = read as f64 / size as f64;
    assert!(share < MAX_SHARE, "read {read} of {size} bytes ({:.1}%)", share * 100.0);
}

#[test]
fn test_page_lookup_matches_full_walk() {
    let store = Store::open(thousand_page_pdf(), OpenOptions::default()).unwrap();
    let all = pages(&store).unwrap();
    assert_eq!(all.len(), PAGES);
    for index in [0, 9, 10, 99, 100, 555, 999] {
        assert_eq!(page(&store, index).unwrap().unwrap().id, all[index].id);
    }
    assert!(page(&store, PAGES).unwrap().is_none());
}
