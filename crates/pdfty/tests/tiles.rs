//! Drawing part of a page on a canvas of its own.

#[expect(dead_code, reason = "each test file uses some of the helpers")]
mod common;

use common::build_pdf;
use pdfty::color::Rgba;
use pdfty::model::{Page, Rect, pages};
use pdfty::ops::Transform;
use pdfty::render::{Bitmap, POINTS_PER_INCH, Placement, RenderOptions, render_page, render_page_at};
use pdfty::{OpenOptions, Store};

const WHITE: Rgba = Rgba { a: 1.0, b: 1.0, g: 1.0, r: 1.0 };
/// The side of the test page, in points.
const SIDE: u32 = 120;
/// Bytes per pixel.
const RGBA: usize = 4;

fn stream(dict: &str, data: &str) -> String {
    format!("<<{dict} /Length {}>>\nstream\n{data}\nendstream", data.len())
}

/// A page that draws `contents`, with the page entries `entries`, a tiling
/// pattern `/P`, a luminosity mask `/M`, overprinting `/O`, a multiplying
/// state `/B` and a damaged image `/Bad`.
fn open(entries: &str, contents: &str) -> (Store, Page) {
    let page = format!(
        "<</Type /Page /Parent 2 0 R /MediaBox [0 0 {SIDE} {SIDE}] /Contents 4 0 R {entries} /Resources <<\
         /Pattern <</P 5 0 R>> /XObject <</Bad 7 0 R>> /ExtGState <</M <</SMask <</S /Luminosity /G 6 0 R>>>> \
         /B <</BM /Multiply>> {}>>>>>>",
        if contents.contains("/O gs") { "/O <</OP true /op true /OPM 1>>" } else { "" }
    );
    let cell = "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 7 7] /XStep 7 /YStep 7 /Resources <<>>";
    let group = "/Type /XObject /Subtype /Form /BBox [10 10 100 100] /Group <</S /Transparency /CS /DeviceGray>>";
    let objects = [
        "<</Type /Catalog /Pages 2 0 R>>".to_owned(),
        "<</Type /Pages /Kids [3 0 R] /Count 1>>".to_owned(),
        page,
        stream("", contents),
        stream(cell, "1 0 0 rg 1 1 3 4 re f"),
        stream(group, "0.7 g 10 10 90 90 re f 0.2 g 30 40 40 25 re f"),
        stream("/Subtype /Image /Width 4 /Height 4 /Filter /JPXDecode", "damaged"),
    ];
    let objects: Vec<&str> = objects.iter().map(String::as_str).collect();
    let store = Store::open(build_pdf(&objects, "/Root 1 0 R"), OpenOptions::default()).unwrap();
    let page = pages(&store).unwrap().remove(0);
    (store, page)
}

/// The page's own transform at two pixels a point.
const TRANSFORM: Transform = Transform { a: 2.0, b: 0.0, c: 0.0, d: -2.0, e: 0.0, f: 240.0 };

/// The tile of `side` pixels whose top left pixel is the page's `(x, y)`.
fn draw_tile(store: &Store, page: &Page, x: i32, y: i32, side: u32) -> Bitmap {
    let clip = Rect { x0: 0.0, x1: 120.0, y0: 0.0, y1: 120.0 };
    let placement = Placement { background: WHITE, clip, height: side, transform: TRANSFORM, width: side, x, y };
    render_page_at(store, page, &placement).unwrap()
}

#[test]
fn test_tiles_match_the_whole_page() {
    let shapes = "0.8 0.1 0 0.1 k 5 5 70 80 re f 0 0.9 0.7 0 k 40 30 m 110 50 l 60 115 l f 3 w 20 100 m 100 12 l S";
    let cases = [
        ("a plain page", "", shapes.to_owned()),
        ("a page that blends in CMYK", "/Group <</S /Transparency /CS /DeviceCMYK>>", format!("/B gs {shapes}")),
        ("overprinting", "", format!("/O gs {shapes}")),
        ("a soft mask", "", format!("/M gs {shapes}")),
        ("a tiling pattern", "", "/Pattern cs /P scn 12 9 95 100 re f".to_owned()),
    ];
    for (name, entries, contents) in cases {
        let (store, page) = open(entries, &contents);
        let options = RenderOptions { background: WHITE, dpi: 2.0 * POINTS_PER_INCH };
        let whole = render_page(&store, &page, &options).unwrap();
        assert!(whole.data.iter().any(|&byte| byte != u8::MAX), "{name} draws something");
        let side = 80;
        for (x, y) in [(0_u32, 0_u32), (80, 80), (160, 80), (37, 91)] {
            let tile = draw_tile(&store, &page, x.cast_signed(), y.cast_signed(), side);
            for row in 0..side {
                let at = ((y + row) * whole.width + x) as usize * RGBA;
                let len = side as usize * RGBA;
                let start = row as usize * len;
                assert_eq!(tile.data[start..start + len], whole.data[at..at + len], "{name}: row {row} at {x}, {y}");
            }
        }
    }
}

#[test]
fn test_image_off_the_tile_is_not_decoded() {
    let warnings = |x, y| {
        // The image lies in the page's lower left corner.
        let (store, page) = open("", "20 0 0 20 0 0 cm /Bad Do");
        draw_tile(&store, &page, x, y, 60);
        store.warnings().len()
    };
    assert_eq!(warnings(120, 0), 0);
    assert_eq!(warnings(0, 180), 1);
}

#[test]
fn test_clip_hides_the_rest_of_the_page() {
    let (store, page) = open("", "0 g 0 0 120 120 re f");
    let transform = Transform { a: 1.0, b: 0.0, c: 0.0, d: -1.0, e: 0.0, f: 10.0 };
    let clip = Rect { x0: 0.0, x1: 4.0, y0: 0.0, y1: 10.0 };
    let placement = Placement { background: WHITE, clip, height: 10, transform, width: 10, x: 0, y: 0 };
    let bitmap = render_page_at(&store, &page, &placement).unwrap();
    let dark = bitmap.data.chunks(RGBA).filter(|pixel| pixel[0] == 0).count();
    assert_eq!(dark, 40);
}
