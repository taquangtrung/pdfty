//! Saving: full rewrites and incremental updates, read back by pdfty.

mod common;

use bytes::Bytes;
use common::{build_pdf, two_page_pdf};
use pdfty::error::Warning;
use pdfty::model::pages;
use pdfty::write::{SaveMode, SaveOptions, save};
use pdfty::{Dictionary, Name, Object, ObjectId};
use pdfty::{Error, OpenOptions, Store};

fn open(data: impl Into<Bytes>) -> Store {
    Store::open(data.into(), OpenOptions::default()).unwrap()
}

fn page_sizes(store: &Store) -> Vec<(f64, f64, u16)> {
    pages(store)
        .unwrap()
        .iter()
        .map(|page| {
            let media = page.media_box(store).unwrap();
            (media.width(), media.height(), page.rotation(store).unwrap())
        })
        .collect()
}

#[test]
fn test_full_rewrite_keeps_pages_and_drops_unreachable_objects() {
    let original = open(two_page_pdf());
    for options in
        [SaveOptions::default(), SaveOptions::default().with_compress_streams(true).with_object_streams(true)]
    {
        let saved = save(&original, SaveMode::FullRewrite, &options).unwrap();
        let reopened = open(saved);
        assert_eq!(page_sizes(&reopened), page_sizes(&original));
        assert_eq!(reopened.warnings(), []);
        // Six objects, plus an object stream and a cross-reference stream when packed.
        assert_eq!(reopened.object_ids().len(), if options.object_streams { 8 } else { 6 });
    }
}

#[test]
fn test_full_rewrite_with_object_streams_is_pdf_1_5() {
    let saved =
        save(&open(two_page_pdf()), SaveMode::FullRewrite, &SaveOptions::default().with_object_streams(true)).unwrap();
    assert!(saved.starts_with(b"%PDF-1.7"));
    let old = build_pdf(&["<</Type /Catalog /Pages 2 0 R>>", "<</Type /Pages /Kids []>>"], "/Root 1 0 R").to_vec();
    let mut old_header = old.clone();
    old_header[5..8].copy_from_slice(b"1.3");
    let saved =
        save(&open(old_header), SaveMode::FullRewrite, &SaveOptions::default().with_object_streams(true)).unwrap();
    assert!(saved.starts_with(b"%PDF-1.5"));
}

#[test]
fn test_incremental_update_keeps_original_bytes_as_prefix() {
    let original_bytes = two_page_pdf();
    let mut store = open(original_bytes.clone());
    let page = ObjectId::new(3, 0);
    let mut dict = store.get(page).unwrap().as_dict().unwrap().clone();
    dict.insert(b"Rotate", 180);
    store.update(page, Object::Dictionary(dict));
    let added = store.insert(Object::Dictionary(Dictionary::from_iter([(Name::from(b"Title"), Object::Integer(1))])));

    let saved = save(&store, SaveMode::Incremental, &SaveOptions::default()).unwrap();
    assert!(saved.starts_with(&original_bytes));
    let reopened = open(saved);
    assert_eq!(page_sizes(&reopened)[0].2, 180);
    assert_eq!(reopened.get(added).unwrap().as_dict().unwrap().get(b"Title"), Some(&Object::Integer(1)));
}

#[test]
fn test_incremental_update_of_xref_stream_file_appends_a_stream() {
    let compact =
        save(&open(two_page_pdf()), SaveMode::FullRewrite, &SaveOptions::default().with_object_streams(true)).unwrap();
    let mut store = open(compact.clone());
    store.delete(ObjectId::new(4, 0));
    let saved = save(&store, SaveMode::Incremental, &SaveOptions::default()).unwrap();
    let appended = &saved[compact.len()..];
    assert!(appended.windows(11).any(|w| w == b"/Type /XRef"));
    assert!(!appended.windows(7).any(|w| w == b"trailer"));
    assert_eq!(*open(saved).get(ObjectId::new(4, 0)).unwrap(), Object::Null);
}

#[test]
fn test_incremental_save_of_repaired_file_becomes_full_rewrite() {
    let mut data = two_page_pdf().to_vec();
    let at = data.windows(9).rposition(|w| w == b"startxref").unwrap();
    data.truncate(at);
    let mut store = open(data);
    store.update(ObjectId::new(6, 0), Object::Integer(5));
    let saved = save(&store, SaveMode::Incremental, &SaveOptions::default()).unwrap();
    assert!(store.warnings().contains(&Warning::RewroteRepairedFile));
    let reopened = open(saved);
    assert!(!reopened.is_repaired());
    assert_eq!(pages(&reopened).unwrap().len(), 2);
}

#[test]
fn test_full_rewrite_of_signed_file_needs_permission() {
    let data = build_pdf(
        &["<</Type /Catalog /Pages 2 0 R /AcroForm <</SigFlags 3 /Fields []>>>>", "<</Type /Pages /Kids []>>"],
        "/Root 1 0 R",
    );
    let store = open(data);
    assert!(matches!(
        save(&store, SaveMode::FullRewrite, &SaveOptions::default()),
        Err(Error::WouldInvalidateSignatures)
    ));
    let allowed = SaveOptions::default().with_allow_invalidating_signatures(true);
    assert!(save(&store, SaveMode::FullRewrite, &allowed).is_ok());
}

#[test]
fn test_compression_shrinks_unfiltered_streams_and_reads_back() {
    let body = "q 1 0 0 1 0 0 cm ".repeat(40);
    let data = build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R>>",
            "<</Type /Pages /Kids [3 0 R]>>",
            "<</Type /Page /Contents 4 0 R>>",
            &format!("<</Length {}>>\nstream\n{body}\nendstream", body.len()),
        ],
        "/Root 1 0 R",
    );
    let saved =
        save(&open(data.clone()), SaveMode::FullRewrite, &SaveOptions::default().with_compress_streams(true)).unwrap();
    assert!(saved.len() < data.len());
    let reopened = open(saved);
    let contents = reopened.get(ObjectId::new(4, 0)).unwrap();
    let stream = contents.as_stream().unwrap();
    let steps = pdfty::filter::filter_steps(&stream.dict).unwrap();
    let decoded = pdfty::filter::decode(stream.data.clone(), &steps, reopened.limits()).unwrap();
    assert_eq!(decoded.data, body.as_bytes());
}

#[test]
fn test_full_rewrite_keeps_a_page_held_directly_in_kids() {
    let original = open(build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R>>",
            "<</Type /Pages /Kids [<</Type /Page /MediaBox [0 0 300 400]>> 3 0 R] /Count 2>>",
            "<</Type /Page /Parent 2 0 R /MediaBox [0 0 100 200]>>",
        ],
        "/Root 1 0 R",
    ));
    let reopened = open(save(&original, SaveMode::FullRewrite, &SaveOptions::default()).unwrap());
    assert_eq!(page_sizes(&reopened), [(300.0, 400.0, 0), (100.0, 200.0, 0)]);
}
