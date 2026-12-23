//! Reading the outline and the links, and the destinations they lead to.

mod common;

use common::build_pdf;
use pdfty::model::{Destination, Link, OutlineItem, Rect, Target, View, Xyz, links, outline, pages};
use pdfty::{Name, ObjectId};
use pdfty::{OpenOptions, Store};

/// Two pages, an outline whose last item loops back to the first, named
/// destinations both by name and in a name tree, and five annotations.
fn structured_pdf() -> Store {
    let data = build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R /Outlines 5 0 R /Dests <</Intro [3 0 R /Fit]>> /Names <</Dests 10 0 R>>>>",
            "<</Type /Pages /Kids [3 0 R 4 0 R] /Count 2>>",
            "<</Type /Page /Parent 2 0 R /Annots [11 0 R 12 0 R 13 0 R 14 0 R 15 0 R]>>",
            "<</Type /Page /Parent 2 0 R>>",
            "<</Type /Outlines /First 6 0 R /Count 3>>",
            "<</Title (Intro) /Parent 5 0 R /Dest /Intro /Next 7 0 R /First 8 0 R /Count 1>>",
            "<</Title <FEFF0042002000E9> /Parent 5 0 R /A <</S /URI /URI (https://example.com)>> /Next 6 0 R>>",
            "<</Title (Chapter \\200) /Parent 6 0 R /A <</S /GoTo /D (chap)>> /Next 9 0 R>>",
            "<</Title (Next) /Parent 6 0 R /A <</S /Named /N /NextPage>>>>",
            "<</Kids [16 0 R]>>",
            "<</Type /Annot /Subtype /Link /Rect [100 200 10 20] /A <</S /URI /URI (https://example.com/a)>>>>",
            "<</Subtype /Link /Rect [0 0 5 5] /Dest [1 /FitH 300]>>",
            "<</Subtype /Text /Rect [0 0 1 1]>>",
            "<</Subtype /Link /Dest /Intro>>",
            "<</Subtype /Link /Rect [1 1 2 2] /Dest (chap)>>",
            "<</Limits [(chap) (chap)] /Names [(chap) <</D [4 0 R /XYZ 10 20 null]>>]>>",
        ],
        "/Root 1 0 R",
    );
    Store::open(data, OpenOptions::default()).unwrap()
}

fn on(page: u32, view: View) -> Target {
    Target::Destination(Destination { page: ObjectId::new(page, 0), view })
}

fn item(title: &str, target: Option<Target>, children: Vec<OutlineItem>) -> OutlineItem {
    OutlineItem { open: !children.is_empty(), children, target, title: title.to_owned() }
}

#[test]
fn test_outline_reads_titles_targets_and_nesting_and_stops_at_a_loop() {
    let store = structured_pdf();
    let chapter = Some(on(4, View::Xyz(Xyz { left: Some(10.0), top: Some(20.0), zoom: None })));
    let expected = [
        item(
            "Intro",
            Some(on(3, View::Fit)),
            vec![
                item("Chapter \u{2022}", chapter, Vec::new()),
                item("Next", Some(Target::Action(Name::from(b"Named"))), Vec::new()),
            ],
        ),
        item("B \u{E9}", Some(Target::Uri("https://example.com".to_owned())), Vec::new()),
    ];
    assert_eq!(outline(&store).unwrap(), expected);
}

#[test]
fn test_links_of_a_page_resolve_numbers_and_names_and_skip_the_rest() {
    let store = structured_pdf();
    let first = &pages(&store).unwrap()[0];
    let link = |x0, y0, x1, y1, target| Link { rect: Rect { x0, x1, y0, y1 }, target };
    let expected = [
        link(10.0, 20.0, 100.0, 200.0, Some(Target::Uri("https://example.com/a".to_owned()))),
        // Page number 1 is the second page.
        link(0.0, 0.0, 5.0, 5.0, Some(on(4, View::FitWidth(Some(300.0))))),
        link(1.0, 1.0, 2.0, 2.0, Some(on(4, View::Xyz(Xyz { left: Some(10.0), top: Some(20.0), zoom: None })))),
    ];
    assert_eq!(links(&store, first).unwrap(), expected);
}

#[test]
fn test_link_to_a_name_without_a_place_keeps_the_name() {
    let data = build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R /Dests <</Broken null>>>>",
            "<</Type /Pages /Kids [3 0 R] /Count 1>>",
            "<</Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R 6 0 R]>>",
            "<</Subtype /Link /Rect [0 0 1 1] /Dest (cite.knuth)>>",
            "<</Subtype /Link /Rect [0 0 1 1] /A <</S /GoTo /D /Broken>>>>",
            "<</Subtype /Link /Rect [0 0 1 1] /Dest [9 /Fit]>>",
        ],
        "/Root 1 0 R",
    );
    let store = Store::open(data, OpenOptions::default()).unwrap();
    let targets: Vec<_> =
        links(&store, &pages(&store).unwrap()[0]).unwrap().into_iter().map(|link| link.target).collect();
    let unresolved = |name: &[u8]| Some(Target::UnresolvedDestination(name.to_vec()));
    // Page 9 does not exist, and has no name to keep.
    assert_eq!(targets, [unresolved(b"cite.knuth"), unresolved(b"Broken"), None]);
}

#[test]
fn test_document_without_outline_has_no_items() {
    let store = Store::open(common::two_page_pdf(), OpenOptions::default()).unwrap();
    assert_eq!(outline(&store).unwrap(), []);
    assert_eq!(links(&store, &pages(&store).unwrap()[0]).unwrap(), []);
}
