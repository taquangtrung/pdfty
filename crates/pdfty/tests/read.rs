//! Reading whole files: clean ones, broken ones, and hostile ones.

mod common;

use bytes::Bytes;
use common::{build_pdf, two_page_pdf};
use pdfty::error::Warning;
use pdfty::model::{DIRECT_PAGE, Rect, page, page_count, pages};
use pdfty::{Error, OpenOptions, Store};
use pdfty::{Object, ObjectId};

fn open(data: Bytes) -> Store {
    Store::open(data, OpenOptions::default()).unwrap()
}

#[test]
fn test_pages_inherit_media_box_and_rotation() {
    let store = open(two_page_pdf());
    let pages = pages(&store).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].media_box(&store).unwrap(), Rect { x0: 0.0, x1: 595.0, y0: 0.0, y1: 842.0 });
    assert_eq!(pages[0].rotation(&store).unwrap(), 90);
    assert_eq!(pages[1].media_box(&store).unwrap().width(), 200.0);
    assert_eq!(pages[1].rotation(&store).unwrap(), 270);
    assert_eq!(store.warnings(), []);
}

#[test]
fn test_stream_with_indirect_length_is_read() {
    let store = open(two_page_pdf());
    let contents = store.get(ObjectId::new(5, 0)).unwrap();
    assert_eq!(&contents.as_stream().unwrap().data[..], b"BT ET");
}

#[test]
fn test_wrong_startxref_is_repaired() {
    let mut data = two_page_pdf().to_vec();
    let at = data.windows(9).rposition(|w| w == b"startxref").unwrap();
    data.truncate(at);
    data.extend(b"startxref\n12\n%%EOF\n");
    let store = open(Bytes::from(data));
    assert_eq!(pages(&store).unwrap().len(), 2);
    assert!(store.is_repaired());
    assert!(matches!(store.warnings()[0], Warning::RebuiltXref(_)));
}

/// The two-page file with 7 bytes inserted after the header and `startxref`
/// fixed, so the xref table is found but every offset in it is 7 bytes short.
fn shifted_offsets_pdf() -> Bytes {
    let data = two_page_pdf().to_vec();
    let at = data.windows(9).rposition(|w| w == b"startxref").unwrap();
    let startxref: usize = std::str::from_utf8(&data[at + 10..data.len() - 7]).unwrap().trim().parse().unwrap();
    let mut shifted = data[..at].to_vec();
    shifted.splice(9..9, *b"%junk\r\n");
    shifted.extend(format!("startxref\n{}\n%%EOF\n", startxref + 7).bytes());
    Bytes::from(shifted)
}

#[test]
fn test_shifted_offsets_are_repaired_on_first_bad_lookup() {
    let store = open(shifted_offsets_pdf());
    assert!(!store.is_repaired());
    assert_eq!(pages(&store).unwrap().len(), 2);
    assert!(store.is_repaired());
}

#[test]
fn test_missing_xref_and_trailer_are_rebuilt() {
    let data = b"%PDF-1.4\n1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n2 0 obj <</Type /Pages /Kids [3 0 R]>> endobj\n3 0 obj <</Type /Page>> endobj\n";
    let store = open(Bytes::from_static(data));
    assert_eq!(pages(&store).unwrap().len(), 1);
}

#[test]
fn test_strict_mode_fails_on_repair() {
    let options = OpenOptions::default().with_strict(true);
    let store = Store::open(shifted_offsets_pdf(), options).unwrap();
    assert!(matches!(pages(&store), Err(Error::Strict(Warning::MisplacedObject(_)))));
}

#[test]
fn test_page_tree_cycle_terminates() {
    let data = build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R>>",
            "<</Type /Pages /Kids [3 0 R 2 0 R]>>",
            "<</Type /Pages /Kids [2 0 R 4 0 R]>>",
            "<</Type /Page>>",
        ],
        "/Root 1 0 R",
    );
    let store = open(data);
    assert_eq!(pages(&store).unwrap().len(), 1);
}

#[test]
fn test_page_held_directly_in_kids_is_read_in_order() {
    let data = build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R>>",
            "<</Type /Pages /Kids [3 0 R <</Type /Page /MediaBox [0 0 10 20]>> 3 0 R] /Count 2>>",
            "<</Type /Page /MediaBox [0 0 30 40]>>",
        ],
        "/Root 1 0 R",
    );
    let store = open(data);
    let pages = pages(&store).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[1].id, DIRECT_PAGE);
    assert_eq!(pages[1].media_box(&store).unwrap(), Rect { x0: 0.0, x1: 10.0, y0: 0.0, y1: 20.0 });
    // Looking a page up by index finds the direct one too.
    assert_eq!(page(&store, 1).unwrap().map(|page| page.id), Some(DIRECT_PAGE));
}

#[test]
fn test_null_kid_stands_as_an_empty_page() {
    let data = build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R>>",
            "<</Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 30 40]>>",
            "<</Type /Page /Parent 2 0 R /MediaBox [0 0 100 50]>>",
            "null",
            "<</Type /Page /Parent 2 0 R /MediaBox [0 0 100 50]>>",
        ],
        "/Root 1 0 R",
    );
    let store = open(data);
    let null = ObjectId::new(4, 0);
    // The other readers count the null kid, so the pages after it keep their numbers.
    assert_eq!(page_count(&store).unwrap(), 3);
    let pages = pages(&store).unwrap();
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[1].id, null);
    assert_eq!(pages[1].dict.get(b"Type"), None);
    // An empty page shows with what it inherits.
    assert_eq!(pages[1].media_box(&store).unwrap(), Rect { x0: 0.0, x1: 30.0, y0: 0.0, y1: 40.0 });
    // Looking pages up by index agrees with the walk.
    assert_eq!(page(&store, 1).unwrap().map(|page| page.id), Some(null));
    assert_eq!(page(&store, 2).unwrap().map(|page| page.id), Some(ObjectId::new(5, 0)));
    assert!(store.warnings().iter().any(|warning| matches!(warning, Warning::NullPage(id) if *id == null)));
}

#[test]
fn test_view_box_is_the_crop_box_even_past_the_media_box() {
    let data = build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R>>",
            "<</Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3>>",
            "<</Type /Page /Parent 2 0 R /MediaBox [0 0 100 50] /CropBox [0 0 200 80] /UserUnit 2>>",
            "<</Type /Page /Parent 2 0 R /MediaBox [0 0 0 0]>>",
            "<</Type /Page /Parent 2 0 R /MediaBox [0 0 100 0.5] /UserUnit -1>>",
        ],
        "/Root 1 0 R",
    );
    let store = open(data);
    let pages = pages(&store).unwrap();
    assert_eq!(pages[0].view_box(&store).unwrap(), Rect { x0: 0.0, x1: 200.0, y0: 0.0, y1: 80.0 });
    assert_eq!(pages[0].user_unit(&store).unwrap(), 2.0);
    // An empty box shows as US Letter, a sliver as a point square.
    assert_eq!(pages[1].view_box(&store).unwrap(), Rect { x0: 0.0, x1: 612.0, y0: 0.0, y1: 792.0 });
    assert_eq!(pages[2].view_box(&store).unwrap(), Rect { x0: 0.0, x1: 1.0, y0: 0.0, y1: 1.0 });
    assert_eq!(pages[2].user_unit(&store).unwrap(), 1.0);
}

#[test]
fn test_missing_object_reads_as_null() {
    let store = open(two_page_pdf());
    assert_eq!(*store.get(ObjectId::new(99, 0)).unwrap(), pdfty::Object::Null);
}

#[test]
fn test_cancel_flag_stops_reading() {
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let options = OpenOptions::default().with_limits(pdfty::Limits::default().with_cancel(Some(cancel)));
    assert!(matches!(Store::open(two_page_pdf(), options), Err(Error::Cancelled)));
}

#[test]
fn test_pages_are_recovered_when_the_catalog_is_lost() {
    let data = b"%PDF-1.4\n1 0 obj <</Type /Pages /Kids [3 0 R 2 0 R] /MediaBox [0 0 300 400]>> endobj\n2 0 obj <</Type /Page /Parent 1 0 R>> endobj\n3 0 obj <</Type /Page /Parent 1 0 R /Rotate 90>> endobj\n";
    let store = open(Bytes::from_static(data));
    let pages = pages(&store).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].media_box(&store).unwrap(), Rect { x0: 0.0, x1: 300.0, y0: 0.0, y1: 400.0 });
    let root = store.catalog().unwrap().as_dict().unwrap().get(b"Pages").cloned();
    assert_eq!(pages[0].dict.get(b"Parent"), root.as_ref());
    assert!(store.warnings().iter().any(|warning| matches!(warning, Warning::RebuiltXref(_))));
}

#[test]
fn test_page_count_trusts_only_consistent_counts() {
    let consistent = b"%PDF-1.4\n1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n2 0 obj <</Type /Pages /Kids [3 0 R 4 0 R] /Count 3>> endobj\n3 0 obj <</Type /Page /Parent 2 0 R>> endobj\n4 0 obj <</Type /Pages /Parent 2 0 R /Kids [5 0 R 6 0 R] /Count 2>> endobj\n5 0 obj <</Type /Page /Parent 4 0 R>> endobj\n6 0 obj <</Type /Page /Parent 4 0 R>> endobj\ntrailer <</Root 1 0 R>>\n";
    assert_eq!(page_count(&open(Bytes::from_static(consistent))).unwrap(), 3);
    let lying = b"%PDF-1.4\n1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n2 0 obj <</Type /Pages /Kids [3 0 R] /Count 99>> endobj\n3 0 obj <</Type /Page /Parent 2 0 R>> endobj\ntrailer <</Root 1 0 R>>\n";
    assert_eq!(page_count(&open(Bytes::from_static(lying))).unwrap(), 1);
    let repeated = b"%PDF-1.4
1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj
2 0 obj <</Type /Pages /Kids [3 0 R 3 0 R] /Count 2>> endobj
3 0 obj <</Type /Page /Parent 2 0 R>> endobj
trailer <</Root 1 0 R>>
";
    assert_eq!(page_count(&open(Bytes::from_static(repeated))).unwrap(), 1);
}

/// A file whose only object stream has its `/Length` in object 6, which is
/// kept inside that same stream, behind a cross-reference stream.
fn object_stream_measured_by_itself() -> Bytes {
    let mut file = b"%PDF-1.7\n".to_vec();
    let mut offsets = [0_u32; 8];
    let mut push = |file: &mut Vec<u8>, number: usize, body: &[u8]| {
        offsets[number] = u32::try_from(file.len()).unwrap();
        file.extend(body);
    };
    push(&mut file, 1, b"1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n");
    push(&mut file, 2, b"2 0 obj <</Type /Pages /Kids [] /Count 0>> endobj\n");
    push(&mut file, 5, b"5 0 obj <</Type /ObjStm /N 1 /First 4 /Length 6 0 R>> stream\n6 0 3\nendstream endobj\n");
    let startxref = file.len();
    offsets[7] = u32::try_from(startxref).unwrap();
    let mut rows = Vec::new();
    for (number, offset) in offsets.iter().enumerate() {
        let (kind, field) = match number {
            1 | 2 | 5 | 7 => (1, *offset),
            6 => (2, 5),
            _ => (0, 0),
        };
        rows.push(kind);
        rows.extend(field.to_be_bytes());
        rows.push(0);
    }
    file.extend(
        format!("7 0 obj <</Type /XRef /Size 8 /W [1 4 1] /Root 1 0 R /Length {}>> stream\n", rows.len()).bytes(),
    );
    file.extend(&rows);
    file.extend(format!("\nendstream endobj\nstartxref\n{startxref}\n%%EOF\n").bytes());
    Bytes::from(file)
}

#[test]
fn test_object_stream_whose_length_is_inside_it_terminates() {
    // Reading object 6 used to recurse between the stream and its length
    // until the stack overflowed.
    let store = open(object_stream_measured_by_itself());
    assert!(store.get(ObjectId::new(6, 0)).is_ok());
}

#[test]
fn test_object_numbered_at_the_top_of_u32_leaves_room_for_new_objects() {
    let file = b"%PDF-1.7\n1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n";
    let mut data = file.to_vec();
    data.extend(
        format!(
            "xref\n0 2\n0000000000 65535 f \n0000000009 00000 n \n4294967295 1\n0000000000 65535 f \n\
             trailer <</Root 1 0 R /Size 2>>\nstartxref\n{}\n%%EOF\n",
            file.len()
        )
        .bytes(),
    );
    let mut store = open(Bytes::from(data));
    let id = store.insert(Object::Integer(1));
    assert_eq!(id, ObjectId::new(2, 0));
    assert!(store.get(ObjectId::new(1, 0)).unwrap().as_dict().is_ok());
}
