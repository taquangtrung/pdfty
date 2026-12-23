//! Page edits, each saved and read back.

mod common;

use bytes::Bytes;
use common::{build_pdf, two_page_pdf};
use pdfty::error::{PageEditError, PageOutOfRange};
use pdfty::model::{Rect, append_pages, extract_pages, pages, remove_pages, reorder_pages, set_crop_box, set_rotation};
use pdfty::write::{SaveMode, SaveOptions, save};
use pdfty::{Dictionary, Name, Object};
use pdfty::{Error, Limits, OpenOptions, Store};

fn open(data: impl Into<Bytes>) -> Store {
    Store::open(data.into(), OpenOptions::default()).unwrap()
}

fn saved_and_reopened(store: &Store, mode: SaveMode) -> Store {
    open(save(store, mode, &SaveOptions::default()).unwrap())
}

/// Each page's width, which tells the test pages apart.
fn widths(store: &Store) -> Vec<f64> {
    pages(store).unwrap().iter().map(|page| page.media_box(store).unwrap().width()).collect()
}

/// Three pages of widths 100, 200 and 300 under a nested tree that gives
/// them an inherited rotation.
fn three_page_pdf() -> Bytes {
    build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R>>",
            "<</Type /Pages /Kids [3 0 R 6 0 R] /Count 3 /Rotate 90>>",
            "<</Type /Page /Parent 2 0 R /MediaBox [0 0 100 50]>>",
            "<</Type /Page /Parent 6 0 R /MediaBox [0 0 200 50]>>",
            "<</Type /Page /Parent 6 0 R /MediaBox [0 0 300 50]>>",
            "<</Type /Pages /Parent 2 0 R /Kids [4 0 R 5 0 R] /Count 2>>",
        ],
        "/Root 1 0 R",
    )
}

#[test]
fn test_reorder_keeps_inherited_rotation() {
    let mut store = open(three_page_pdf());
    reorder_pages(&mut store, &[2, 0, 1]).unwrap();
    for mode in [SaveMode::Incremental, SaveMode::FullRewrite] {
        let reopened = saved_and_reopened(&store, mode);
        assert_eq!(widths(&reopened), [300.0, 100.0, 200.0]);
        let rotations: Vec<u16> =
            pages(&reopened).unwrap().iter().map(|page| page.rotation(&reopened).unwrap()).collect();
        assert_eq!(rotations, [90, 90, 90]);
    }
}

#[test]
fn test_remove_pages_updates_count() {
    let mut store = open(three_page_pdf());
    remove_pages(&mut store, &[1]).unwrap();
    let reopened = saved_and_reopened(&store, SaveMode::FullRewrite);
    assert_eq!(widths(&reopened), [100.0, 300.0]);
    let root = reopened.catalog().unwrap();
    let tree = reopened.resolve(root.as_dict().unwrap().get(b"Pages").unwrap()).unwrap();
    assert_eq!(tree.as_dict().unwrap().get(b"Count"), Some(&Object::Integer(2)));
}

#[test]
fn test_page_held_directly_in_kids_is_not_edited() {
    let data = build_pdf(
        &["<</Type /Catalog /Pages 2 0 R>>", "<</Type /Pages /Kids [<</Type /Page>>] /Count 1>>"],
        "/Root 1 0 R",
    );
    let mut store = open(data);
    assert!(matches!(remove_pages(&mut store, &[0]), Err(Error::PageEdit(PageEditError::DirectPage))));
    assert!(matches!(reorder_pages(&mut store, &[0]), Err(Error::PageEdit(PageEditError::DirectPage))));
}

#[test]
fn test_bad_page_index_is_an_error() {
    let mut store = open(three_page_pdf());
    let past_the_end = PageEditError::NoSuchPage(PageOutOfRange { count: 3, index: 3 });
    assert!(matches!(remove_pages(&mut store, &[3]), Err(Error::PageEdit(error)) if error == past_the_end));
    assert!(matches!(reorder_pages(&mut store, &[0, 0]), Err(Error::PageEdit(PageEditError::DuplicatePage(_)))));
    assert!(matches!(set_rotation(&mut store, 0, 45), Err(Error::PageEdit(PageEditError::Rotation(45)))));
}

#[test]
fn test_rotate_and_crop_one_page() {
    let mut store = open(two_page_pdf());
    set_rotation(&mut store, 0, 180).unwrap();
    set_crop_box(&mut store, 1, Rect { x0: 10.0, x1: 110.0, y0: 0.0, y1: 50.0 }).unwrap();
    let reopened = saved_and_reopened(&store, SaveMode::Incremental);
    let pages = pages(&reopened).unwrap();
    assert_eq!(pages[0].rotation(&reopened).unwrap(), 180);
    assert_eq!(pages[1].crop_box(&reopened).unwrap(), Rect { x0: 10.0, x1: 110.0, y0: 0.0, y1: 50.0 });
}

#[test]
fn test_merge_copies_pages_and_their_resources() {
    let mut target = open(two_page_pdf());
    let source = open(three_page_pdf());
    let added = append_pages(&mut target, &source, &[2, 0]).unwrap();
    assert_eq!(added.len(), 2);
    let reopened = saved_and_reopened(&target, SaveMode::FullRewrite);
    assert_eq!(widths(&reopened), [595.0, 200.0, 300.0, 100.0]);
    // The copied pages kept the rotation they inherited in the source.
    assert_eq!(pages(&reopened).unwrap()[2].rotation(&reopened).unwrap(), 90);
    // The second page's contents stream came along.
    let first = &pages(&reopened).unwrap()[0];
    let contents = reopened.resolve(first.dict.get(b"Contents").unwrap()).unwrap();
    assert_eq!(&contents.as_stream().unwrap().data[..], b"BT ET");
}

#[test]
fn test_split_makes_a_document_without_the_other_pages() {
    let source = open(three_page_pdf());
    let part = extract_pages(&source, &[1]).unwrap();
    let saved = save(&part, SaveMode::FullRewrite, &SaveOptions::default()).unwrap();
    let reopened = open(saved);
    assert_eq!(widths(&reopened), [200.0]);
    // Only the catalog, the tree and the page were written.
    assert_eq!(reopened.object_ids().len(), 3);
}

#[test]
fn test_new_document_saves_and_reopens_empty() {
    let store = Store::new(Limits::default());
    let reopened = saved_and_reopened(&store, SaveMode::FullRewrite);
    assert_eq!(pages(&reopened).unwrap(), []);
}

#[test]
fn test_extracting_a_page_follows_a_long_reference_chain() {
    // Each object refers to the next; copying them by recursion overflowed
    // the stack long before the end of the chain.
    const CHAIN: usize = 200_000;
    let mut store = Store::new(Limits::default());
    let mut next = Object::Null;
    for _ in 0..CHAIN {
        next = Object::Reference(store.insert(Object::Dictionary(Dictionary::from_iter([(Name::from(b"N"), next)]))));
    }
    let root = store.catalog().unwrap().as_dict().unwrap().get(b"Pages").and_then(Object::as_reference).unwrap();
    let page = store.insert(Object::Dictionary(Dictionary::from_iter([
        (Name::from(b"Type"), Object::Name(Name::from(b"Page"))),
        (Name::from(b"X"), next),
    ])));
    store.update(
        root,
        Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Pages"))),
            (Name::from(b"Kids"), Object::Array(vec![Object::Reference(page)])),
            (Name::from(b"Count"), Object::Integer(1)),
        ])),
    );
    let extracted = extract_pages(&store, &[0]).unwrap();
    // The page, its chain, the catalog and the page tree.
    assert_eq!(extracted.object_ids().len(), CHAIN + 3);
}
