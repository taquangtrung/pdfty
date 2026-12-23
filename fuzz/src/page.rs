//! The page built from an input's parts, and its image, shading and
//! graphics state.

use bytes::Bytes;
use pdfty::color::Rgba;
use pdfty::device::{Device, draw_page};
use pdfty::model::Page;
use pdfty::ops::Transform;
use pdfty::render::{RenderOptions, render_page};
use pdfty::{Dictionary, Limits, Name, Object, ObjectId, PdfString, Store, Stream, StringFormat};

use super::font::font;
use super::parts::Parts;

// ========================================================================
// Constants
// ========================================================================

/// The operators after the fuzzed content that use every resource, so
/// the font, the image and the shading are read whatever the content does.
const USE_EVERY_RESOURCE: &[u8] =
    b"\nBT /F1 12 Tf 10 10 Td (\\101\\377\\000\\200\\377) Tj [10 (b) -20 (c)] TJ ET\n/Im0 Do\nq 50 0 0 50 10 10 cm /Im0 Do Q\n/Sh0 sh\nq /GS0 gs 0 0 1 rg 0 0 50 50 re f Q\n";

/// The names of the filters an image can carry, by the input's choice.
const IMAGE_FILTERS: [&[u8]; 10] = [
    b"None",
    b"FlateDecode",
    b"LZWDecode",
    b"RunLengthDecode",
    b"ASCIIHexDecode",
    b"ASCII85Decode",
    b"DCTDecode",
    b"JPXDecode",
    b"JBIG2Decode",
    b"CCITTFaxDecode",
];

/// The resolution pages are drawn to pixels at: low, so one run is short.
const DPI: f32 = 20.0;

// ========================================================================
// Page
// ========================================================================

/// The limits every target draws under: small, so one run is short and
/// the fuzzer's memory cap is pdfty's fault if it breaks.
#[must_use]
pub fn limits() -> Limits {
    Limits::default()
        .with_max_cached_image_bytes(8 << 20)
        .with_max_cached_object_stream_bytes(8 << 20)
        .with_max_cached_objects(1024)
        .with_max_cached_shading_bytes(8 << 20)
        .with_max_decoded_size(1 << 20)
        .with_max_depth(24)
        .with_max_form_depth(6)
        .with_max_function_samples(1 << 16)
        .with_max_layer_bytes(8 << 20)
        .with_max_mask_bytes(8 << 20)
        .with_max_operators(100_000)
        .with_max_page_decoded_bytes(8 << 20)
        .with_max_page_pixels(65_536)
        .with_max_shading_triangles(1 << 14)
        .with_max_warnings(16)
        .with_max_xref_chain(16)
}

/// A store holding one page built from `parts`, and the page.
#[must_use]
pub fn page(parts: &Parts<'_>) -> (Store, Page) {
    let mut store = Store::new(limits());
    let font = font(&mut store, parts, parts.choices[0]);
    let font = store.insert(font);
    let image = store.insert(image(parts));
    let shading = store.insert(shading(parts));
    let state = graphics_state(&mut store);
    let state = store.insert(state);
    let dictionary = |entries: Dictionary| Object::Dictionary(entries);
    let resources = Dictionary::from_iter([
        (Name::from(b"ExtGState"), dictionary(Dictionary::from_iter([(Name::from(b"GS0"), Object::Reference(state))]))),
        (Name::from(b"Font"), dictionary(Dictionary::from_iter([(Name::from(b"F1"), Object::Reference(font))]))),
        (Name::from(b"Shading"), dictionary(Dictionary::from_iter([(Name::from(b"Sh0"), Object::Reference(shading))]))),
        (Name::from(b"XObject"), dictionary(Dictionary::from_iter([(Name::from(b"Im0"), Object::Reference(image))]))),
    ]);
    let mut content = Vec::with_capacity(parts.content.len() + USE_EVERY_RESOURCE.len());
    content.extend_from_slice(parts.content);
    content.extend_from_slice(USE_EVERY_RESOURCE);
    let contents = store.insert(stream(Dictionary::new(), &content));
    let dict = Dictionary::from_iter([
        (Name::from(b"Contents"), Object::Reference(contents)),
        (Name::from(b"MediaBox"), numbers(&[0.0, 0.0, 100.0, 100.0])),
        (Name::from(b"Resources"), Object::Dictionary(resources)),
        (Name::from(b"Type"), Object::Name(Name::from(b"Page"))),
    ]);
    (store, Page { dict, id: ObjectId::new(0, 0) })
}

/// Runs the page of `parts` through the interpreter with `device`.
pub fn draw(parts: &Parts<'_>, device: &mut impl Device) {
    let (store, page) = page(parts);
    let _ = draw_page(&store, &page, Transform::IDENTITY, device);
}

/// Draws the page of `parts` to pixels.
pub fn rasterize(parts: &Parts<'_>) {
    let (store, page) = page(parts);
    rasterize_page(&store, &page);
}

/// Draws `page` of `store` to pixels.
pub fn rasterize_page(store: &Store, page: &Page) {
    let options = RenderOptions { background: Rgba { a: 0.0, b: 0.0, g: 0.0, r: 0.0 }, dpi: DPI };
    let _ = render_page(store, page, &options);
}

// ========================================================================
// Resources
// ========================================================================

/// The image, its encoded data `parts.image`.
fn image(parts: &Parts<'_>) -> Object {
    let [_, image_filter, space, width, height, bits, ..] = parts.choices;
    let dict = Dictionary::from_iter([
        (Name::from(b"BitsPerComponent"), Object::Integer(i64::from(1 << (bits % 4)))),
        (Name::from(b"ColorSpace"), color_space(space, parts.image)),
        (Name::from(b"DecodeParms"), decode_parms(parts.image)),
        (Name::from(b"Filter"), Object::Name(Name::from(IMAGE_FILTERS[usize::from(image_filter % 10)]))),
        (Name::from(b"Height"), Object::Integer(i64::from(1 + u16::from(height)))),
        (Name::from(b"Subtype"), Object::Name(Name::from(b"Image"))),
        (Name::from(b"Type"), Object::Name(Name::from(b"XObject"))),
        (Name::from(b"Width"), Object::Integer(i64::from(1 + u16::from(width)))),
    ]);
    stream(dict, parts.image)
}

/// The shading, colored by the function its choice picks.
fn shading(parts: &Parts<'_>) -> Object {
    let [_, _, _, _, _, _, shading_type, function_type, ..] = parts.choices;
    let shading_type = i64::from(1 + shading_type % 7);
    // Two points for an axial shading, two circles for a radial one: any
    // other count and the shading is not read.
    let coords = match shading_type {
        3 => numbers(&[50.0, 50.0, 0.0, 50.0, 50.0, 50.0]),
        _ => numbers(&[0.0, 0.0, 100.0, 0.0]),
    };
    let shading = Object::Dictionary(Dictionary::from_iter([
        (Name::from(b"BitsPerComponent"), Object::Integer(8)),
        (Name::from(b"BitsPerCoordinate"), Object::Integer(8)),
        (Name::from(b"BitsPerFlag"), Object::Integer(8)),
        (Name::from(b"ColorSpace"), Object::Name(Name::from(b"DeviceRGB"))),
        (Name::from(b"Coords"), coords),
        (Name::from(b"Decode"), numbers(&[0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0])),
        (Name::from(b"Domain"), numbers(&[0.0, 1.0])),
        (Name::from(b"Function"), function(function_type, parts.function)),
        (Name::from(b"ShadingType"), Object::Integer(shading_type)),
    ]));
    if (4..=7).contains(&shading_type) {
        stream(shading.as_dict().cloned().unwrap_or_default(), parts.mesh)
    } else {
        shading
    }
}

/// The function `choice` picks, `data` its stream if it has one.
fn function(choice: u8, data: &[u8]) -> Object {
    match choice % 4 {
        0 => stream(
            Dictionary::from_iter([
                (Name::from(b"BitsPerSample"), Object::Integer(8)),
                (Name::from(b"Domain"), numbers(&[0.0, 1.0])),
                (Name::from(b"FunctionType"), Object::Integer(0)),
                (Name::from(b"Range"), numbers(&[0.0, 1.0, 0.0, 1.0, 0.0, 1.0])),
                (Name::from(b"Size"), Object::Array(vec![Object::Integer(2)])),
            ]),
            data,
        ),
        1 => Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"C0"), numbers(&[0.0; 3])),
            (Name::from(b"C1"), numbers(&[1.0; 3])),
            (Name::from(b"Domain"), numbers(&[0.0, 1.0])),
            (Name::from(b"FunctionType"), Object::Integer(2)),
            (Name::from(b"N"), Object::Integer(1)),
        ])),
        2 => Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Bounds"), Object::Array(Vec::new())),
            (Name::from(b"Domain"), numbers(&[0.0, 1.0])),
            (Name::from(b"Encode"), numbers(&[0.0, 1.0])),
            (
                Name::from(b"Functions"),
                Object::Array(vec![Object::Dictionary(Dictionary::from_iter([
                    (Name::from(b"FunctionType"), Object::Integer(2)),
                    (Name::from(b"N"), Object::Integer(1)),
                ]))]),
            ),
            (Name::from(b"FunctionType"), Object::Integer(3)),
        ])),
        _ => stream(
            Dictionary::from_iter([
                (Name::from(b"Domain"), numbers(&[0.0, 1.0])),
                (Name::from(b"FunctionType"), Object::Integer(4)),
                (Name::from(b"Range"), numbers(&[0.0, 1.0, 0.0, 1.0, 0.0, 1.0])),
            ]),
            data,
        ),
    }
}

/// A graphics state that blends, fades, and masks what is drawn under it.
fn graphics_state(store: &mut Store) -> Object {
    let soft_mask = store.insert(Object::Stream(Stream::new(
        Dictionary::from_iter([
            (Name::from(b"BBox"), numbers(&[0.0, 0.0, 100.0, 100.0])),
            (
                Name::from(b"Group"),
                Object::Dictionary(Dictionary::from_iter([
                    (Name::from(b"CS"), Object::Name(Name::from(b"DeviceGray"))),
                    (Name::from(b"S"), Object::Name(Name::from(b"Transparency"))),
                ])),
            ),
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Form"))),
            (Name::from(b"Type"), Object::Name(Name::from(b"XObject"))),
        ]),
        Bytes::from_static(b"0.5 g 0 0 100 100 re f"),
    )));
    Object::Dictionary(Dictionary::from_iter([
        (Name::from(b"BM"), Object::Name(Name::from(b"Multiply"))),
        (
            Name::from(b"SMask"),
            Object::Dictionary(Dictionary::from_iter([
                (Name::from(b"G"), Object::Reference(soft_mask)),
                (Name::from(b"S"), Object::Name(Name::from(b"Luminosity"))),
            ])),
        ),
        (Name::from(b"Type"), Object::Name(Name::from(b"ExtGState"))),
        (Name::from(b"ca"), Object::Real(0.5)),
    ]))
}

/// The image's color space by `choice`; an indexed one looks its colors
/// up in the image's own bytes.
fn color_space(choice: u8, image: &[u8]) -> Object {
    match choice % 4 {
        0 => Object::Name(Name::from(b"DeviceGray")),
        1 => Object::Name(Name::from(b"DeviceRGB")),
        2 => Object::Name(Name::from(b"DeviceCMYK")),
        _ => Object::Array(vec![
            Object::Name(Name::from(b"Indexed")),
            Object::Name(Name::from(b"DeviceRGB")),
            Object::Integer(255),
            Object::String(PdfString {
                bytes: Bytes::copy_from_slice(&image[..image.len().min(768)]),
                format: StringFormat::Literal,
            }),
        ]),
    }
}

/// Predictor and fax parameters from the first bytes of `data`.
fn decode_parms(data: &[u8]) -> Object {
    let byte = |index: usize| i64::from(data.get(index).copied().unwrap_or(0));
    Object::Dictionary(Dictionary::from_iter([
        (Name::from(b"BitsPerComponent"), Object::Integer(1 + byte(0) % 8)),
        (Name::from(b"Colors"), Object::Integer(1 + byte(1) % 4)),
        (Name::from(b"Columns"), Object::Integer(1 + byte(2) % 32)),
        (Name::from(b"K"), Object::Integer(byte(4) % 3 - 1)),
        (Name::from(b"Predictor"), Object::Integer(1 + byte(3) % 15)),
    ]))
}

/// An array of `values`.
pub(crate) fn numbers(values: &[f64]) -> Object {
    Object::Array(values.iter().map(|&value| Object::Real(value)).collect())
}

/// A stream object holding `data`, inserted into `store`.
pub(crate) fn stream_of(store: &mut Store, data: &[u8]) -> ObjectId {
    store.insert(stream(Dictionary::new(), data))
}

/// A stream holding `data` under `dict`.
fn stream(dict: Dictionary, data: &[u8]) -> Object {
    Object::Stream(Stream::new(dict, Bytes::copy_from_slice(data)))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_axial_and_radial_shadings_draw_with_the_input_s_function() {
        for shading_type in [1, 2] {
            let mut choices = [0; 10];
            choices[6] = shading_type;
            choices[7] = 3;
            let pixels = |function: &[u8]| {
                let input = Parts { function, choices, ..Parts::default() }.join();
                let (store, page) = page(&Parts::split(&input));
                let white = Rgba { a: 1.0, b: 1.0, g: 1.0, r: 1.0 };
                render_page(&store, &page, &RenderOptions { background: white, dpi: 20.0 }).expect("the page renders")
            };
            let red = pixels(b"{ pop 1 0 0 }");
            let green = pixels(b"{ pop 0 1 0 }");
            assert_ne!(red.data, green.data, "shading choice {shading_type}");
        }
    }
}
