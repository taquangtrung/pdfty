//! A device written outside the crate, so a type the trait names but the
//! crate root does not re-export fails the build, receives every kind of drawing with types it can name: a path,
//! an image, a shading and, as glyphs rather than outlines, some text.

use std::ops::ControlFlow;

use pdfty::device::{Device, DrawImage, FillPath, FillShading, ShowGlyph, draw_page};
use pdfty::font::{Code, Font};
use pdfty::image::RgbaImage;
use pdfty::model::page;
use pdfty::ops::Transform;
use pdfty::shading::{Shading, ShadingGeometry};
use pdfty::{Dictionary, Limits, Name, Object, Store, Stream};

// ========================================================================
// Constants
// ========================================================================

/// A page that fills a square, draws an image, paints an axial shading
/// and shows two letters of Helvetica.
const CONTENT: &[u8] = b"0 0 1 rg 0 0 10 10 re f q 20 0 0 20 0 0 cm /Im0 Do Q /Sh0 sh BT /F1 12 Tf 10 20 Td (Hi) Tj ET";

// ========================================================================
// Data Structures
// ========================================================================

/// What the device was asked to draw, in order.
#[derive(Debug, PartialEq)]
enum Drawing {
    /// A path filled.
    Fill,
    /// A glyph shown: its code in the font, how far the pen moves past
    /// it in thousandths of the em, and what it says.
    Glyph {
        /// The pen's move past the glyph, in thousandths of the em.
        advance: f32,
        /// The glyph's code.
        code: Code,
        /// The glyph's Unicode, if known.
        unicode: Option<String>,
    },
    /// An image, by its size in pixels.
    Image {
        /// Rows of pixels.
        height: u32,
        /// Columns of pixels.
        width: u32,
    },
    /// A shading, by its geometry.
    Shading(Geometry),
}

/// The geometry of a shading the device received.
#[derive(Debug, PartialEq)]
enum Geometry {
    /// Color varies along a line.
    Axial,
    /// Triangles colored by their corners.
    Mesh,
    /// Triangles colored by their corners' offsets into the stops.
    OffsetMesh,
    /// Color varies between two circles.
    Radial,
}

/// Records what it is asked to draw, taking glyphs and no outlines.
#[derive(Default)]
struct Recorder {
    /// Every drawing, in order.
    drawings: Vec<Drawing>,
}

// ========================================================================
// Recorder
// ========================================================================

impl Device for Recorder {
    fn fill_path(&mut self, _fill: &FillPath<'_>) -> ControlFlow<()> {
        self.drawings.push(Drawing::Fill);
        ControlFlow::Continue(())
    }

    fn supports_glyphs(&self) -> bool {
        true
    }

    fn show_glyph(&mut self, glyph: &ShowGlyph<'_>) -> ControlFlow<()> {
        let ShowGlyph { code, font, unicode, .. } = *glyph;
        self.drawings.push(Drawing::Glyph { advance: advance(font, code), code, unicode: unicode.map(String::from) });
        ControlFlow::Continue(())
    }

    fn supports_outlines(&self) -> bool {
        false
    }

    fn draw_image(&mut self, draw: &DrawImage<'_>) -> ControlFlow<()> {
        let (width, height) = size(draw.image);
        self.drawings.push(Drawing::Image { width, height });
        ControlFlow::Continue(())
    }

    fn fill_shading(&mut self, fill: &FillShading<'_>) -> ControlFlow<()> {
        self.drawings.push(Drawing::Shading(geometry(fill.shading)));
        ControlFlow::Continue(())
    }
}

// ========================================================================
// Helpers
// ========================================================================

fn size(image: &RgbaImage) -> (u32, u32) {
    (image.width, image.height)
}

/// How far `font` moves the pen past `code`, in thousandths of the em.
fn advance(font: &Font, code: Code) -> f32 {
    (font.width(code) * 1000.0).round()
}

fn geometry(shading: &Shading) -> Geometry {
    match shading.geometry {
        ShadingGeometry::Axial(_) => Geometry::Axial,
        ShadingGeometry::Mesh(_) => Geometry::Mesh,
        ShadingGeometry::OffsetMesh(_) => Geometry::OffsetMesh,
        ShadingGeometry::Radial(_) => Geometry::Radial,
    }
}

fn dict(entries: Vec<(&[u8], Object)>) -> Dictionary {
    entries.into_iter().map(|(key, value)| (Name::from(key), value)).collect()
}

fn member(entries: Vec<(&[u8], Object)>) -> Object {
    Object::Dictionary(dict(entries))
}

fn name(value: &[u8]) -> Object {
    Object::Name(Name::from(value))
}

fn numbers(values: &[f64]) -> Object {
    Object::Array(values.iter().map(|&value| Object::Real(value)).collect())
}

// ========================================================================
// Tests
// ========================================================================

#[test]
fn test_device_through_the_facade_receives_every_drawing() {
    let mut store = Store::new(Limits::default());
    let root = store.catalog().unwrap().as_dict().unwrap().get(b"Pages").and_then(Object::as_reference).unwrap();
    let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), CONTENT.to_vec())));
    let image = store.insert(Object::Stream(Stream::new(
        dict(vec![
            (b"BitsPerComponent", Object::Integer(8)),
            (b"ColorSpace", name(b"DeviceRGB")),
            (b"Height", Object::Integer(1)),
            (b"Subtype", name(b"Image")),
            (b"Width", Object::Integer(1)),
        ]),
        vec![255, 0, 0],
    )));
    let function = member(vec![
        (b"C0", numbers(&[0.0; 3])),
        (b"C1", numbers(&[1.0; 3])),
        (b"Domain", numbers(&[0.0, 1.0])),
        (b"FunctionType", Object::Integer(2)),
        (b"N", Object::Integer(1)),
    ]);
    let shading = member(vec![
        (b"ColorSpace", name(b"DeviceRGB")),
        (b"Coords", numbers(&[0.0, 0.0, 100.0, 0.0])),
        (b"Function", function),
        (b"ShadingType", Object::Integer(2)),
    ]);
    let helvetica =
        member(vec![(b"BaseFont", name(b"Helvetica")), (b"Subtype", name(b"Type1")), (b"Type", name(b"Font"))]);
    let resources = member(vec![
        (b"Font", member(vec![(b"F1", helvetica)])),
        (b"Shading", member(vec![(b"Sh0", shading)])),
        (b"XObject", member(vec![(b"Im0", Object::Reference(image))])),
    ]);
    let page_dict = member(vec![
        (b"Contents", Object::Reference(contents)),
        (b"MediaBox", numbers(&[0.0, 0.0, 100.0, 100.0])),
        (b"Resources", resources),
        (b"Type", name(b"Page")),
    ]);
    let page_id = store.insert(page_dict);
    store.update(
        root,
        member(vec![
            (b"Count", Object::Integer(1)),
            (b"Kids", Object::Array(vec![Object::Reference(page_id)])),
            (b"Type", name(b"Pages")),
        ]),
    );
    let first = page(&store, 0).unwrap().unwrap();
    let mut recorder = Recorder::default();
    assert_eq!(draw_page(&store, &first, Transform::IDENTITY, &mut recorder).unwrap(), ControlFlow::Continue(()));
    let letter = |value: u8, advance, text: &str| Drawing::Glyph {
        advance,
        code: Code { len: 1, value: u32::from(value) },
        unicode: Some(text.to_owned()),
    };
    assert_eq!(
        recorder.drawings,
        [
            Drawing::Fill,
            Drawing::Image { height: 1, width: 1 },
            Drawing::Shading(Geometry::Axial),
            letter(b'H', 722.0, "H"),
            letter(b'i', 222.0, "i"),
        ]
    );
}
