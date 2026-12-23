//! Edits a file's form and annotations, then saves it: whatever was edited
//! must be written, open again with the same number of pages, and draw.

#![no_main]

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use pdfty::edit::{
    AnnotationKind, FreeText, NewAnnotation, Stamp, add_annotation, flatten_form, set_annotation_color,
    set_annotation_contents, set_field_value,
};
use pdfty::model::{Rect, annotations, form_fields, pages, remove_annotation};
use pdfty::write::{SaveMode, SaveOptions, save};
use pdfty::{OpenOptions, Store};
use pdfty_fuzz::{limits, rasterize_page};

/// The most fields and annotations edited in one run, so one run is short.
const MAX_EDITS: usize = 8;

const AREA: Rect = Rect { x0: 10.0, x1: 90.0, y0: 10.0, y1: 40.0 };

fuzz_target!(|data: &[u8]| {
    let options = || OpenOptions::default().with_limits(limits());
    let Ok(mut store) = Store::open(Bytes::copy_from_slice(data), options()) else { return };
    let Ok(before) = pages(&store) else { return };
    fill_form(&mut store);
    if let Some(page) = before.first() {
        for annotation in annotations(&store, page).unwrap_or_default().into_iter().take(MAX_EDITS) {
            let Some(id) = annotation.id else { continue };
            let _ = set_annotation_contents(&mut store, id, Some("edited (text)\nin two lines"));
            let _ = set_annotation_color(&mut store, id, [0.2, 0.4, 0.6]);
        }
        add_annotations(&mut store);
    }
    if data.len().is_multiple_of(2) {
        let _ = flatten_form(&mut store);
    }
    let save_options = SaveOptions::default().with_allow_invalidating_signatures(true);
    let Ok(saved) = save(&store, SaveMode::FullRewrite, &save_options) else { return };
    let reopened = Store::open(Bytes::from(saved), options()).expect("a saved file must reopen");
    let after = pages(&reopened).expect("its pages must read");
    assert_eq!(after.len(), before.len());
    if let Some(page) = after.first() {
        rasterize_page(&reopened, page);
    }
});

/// Sets the first fields to their last option, or to text.
fn fill_form(store: &mut Store) {
    for field in form_fields(store).unwrap_or_default().into_iter().take(MAX_EDITS) {
        let value = field.options.last().map_or("two (words)", String::as_str);
        let _ = set_field_value(store, &field.name, value);
    }
}

/// Adds an annotation of each kind of drawing to the first page, and
/// removes one again.
fn add_annotations(store: &mut Store) {
    let kinds = [
        AnnotationKind::Circle(AREA),
        AnnotationKind::FreeText(FreeText { font_size: 9.0, rect: AREA }),
        AnnotationKind::Highlight(vec![AREA]),
        AnnotationKind::Note(AREA),
        AnnotationKind::Stamp(Stamp { label: "Approved".to_owned(), rect: AREA }),
    ];
    let mut added = None;
    for kind in kinds {
        let mut annotation = NewAnnotation::new(kind);
        annotation.contents = Some("new".to_owned());
        added = add_annotation(store, 0, &annotation).ok().or(added);
    }
    if let Some(id) = added {
        let _ = remove_annotation(store, 0, id);
    }
}
