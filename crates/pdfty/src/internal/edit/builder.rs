//! A builder for new documents: pages of text, vector graphics and
//! images, with links between them and an outline.
//!
//! Each page records its content as operators; the fonts it uses are cut
//! down to the glyphs shown and written, with the pages, when the
//! document is finished.

use std::collections::BTreeSet;

use crate::document::Document;
use crate::internal::content::ops::{Curve, FontSelection, Op, Point, Rectangle, Transform, write_ops};
use crate::internal::core::error::Error;
use crate::internal::core::limits::Limits;
use crate::internal::core::model::{StandardFont, encode_text};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString, Stream};
use crate::internal::edit::font::{FontEmbedder, FontError};
use crate::internal::edit::standard_text::StandardText;
use bytes::Bytes;
use miniz_oxide::deflate::compress_to_vec_zlib;
use thiserror::Error;

// ========================================================================
// Constants
// ========================================================================

/// How hard image samples are compressed: miniz's default level.
const FLATE_LEVEL: u8 = 6;
/// Channels in an RGBA sample.
const RGBA: usize = 4;
/// JPEG markers read to find the image's size.
const JPEG_START: [u8; 2] = [0xFF, 0xD8];
const MARKER_PREFIX: u8 = 0xFF;
/// The start-of-frame markers, 0xC0 to 0xCF less these three, which are
/// not frames: DHT, JPG and DAC.
const FIRST_FRAME: u8 = 0xC0;
const LAST_FRAME: u8 = 0xCF;
const NOT_FRAMES: [u8; 3] = [0xC4, 0xC8, 0xCC];
/// Markers that stand alone, with no length after them.
const FIRST_RESTART: u8 = 0xD0;
const LAST_RESTART: u8 = 0xD7;
/// The application marker Adobe writes, which marks inverted CMYK.
const APP14: u8 = 0xEE;
const ADOBE: &[u8] = b"Adobe";

// ========================================================================
// Data Structures
// ========================================================================

/// A new document, built page by page: see [`add_page`](Self::add_page).
#[derive(Debug)]
pub struct DocumentBuilder {
    fonts: Vec<BuiltFont>,
    images: Vec<ObjectId>,
    outline: Vec<OutlineEntry>,
    pages: Vec<PageDraft>,
    store: Store,
}

/// A font added to a [`DocumentBuilder`], to show text with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontId(usize);

/// An image added to a [`DocumentBuilder`], to place on pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageId(usize);

/// Draws one page of a [`DocumentBuilder`]: graphics, text and images in
/// default user space, points from the bottom-left corner, and links.
#[derive(Debug)]
pub struct PageBuilder<'a> {
    builder: &'a mut DocumentBuilder,
    index: usize,
}

/// Why a document could not be built.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum BuildError {
    /// A font could not be embedded.
    #[error(transparent)]
    Font(#[from] FontError),
    /// The image data is not what its call takes: no JPEG frame, or
    /// samples that do not fill the size given.
    #[error("the image data does not match: {0}")]
    Image(&'static str),
    /// A link or outline item names a page the document does not have.
    #[error("no page {0}")]
    NoPage(usize),
    /// The document could not be written.
    #[error(transparent)]
    Pdf(#[from] Error),
}

/// A font as the builder holds it until the document is finished.
#[derive(Debug)]
enum BuiltFont {
    Embedded(FontEmbedder),
    Standard(StandardText),
}

/// A page as recorded, written when the document is finished.
#[derive(Debug)]
struct PageDraft {
    fonts: BTreeSet<FontId>,
    images: BTreeSet<ImageId>,
    links: Vec<LinkDraft>,
    ops: Vec<Op>,
    size: [f32; 2],
}

/// A link area on a page.
#[derive(Debug)]
struct LinkDraft {
    area: Rectangle,
    target: LinkTarget,
}

#[derive(Debug)]
enum LinkTarget {
    Page(usize),
    Uri(String),
}

/// One outline item: a title that opens a page.
#[derive(Debug)]
struct OutlineEntry {
    page: usize,
    title: String,
}

/// What a JPEG's frame header says.
struct JpegFrame {
    components: u8,
    height: u16,
    inverted: bool,
    width: u16,
}

// ========================================================================
// DocumentBuilder
// ========================================================================

impl Default for DocumentBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl DocumentBuilder {
    /// An empty document, read under the default [`Limits`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            fonts: Vec::new(),
            images: Vec::new(),
            outline: Vec::new(),
            pages: Vec::new(),
            store: Store::new(Limits::default()),
        }
    }

    /// Adds the TrueType or OpenType face at `index` of `data`, to be
    /// embedded with only the glyphs the document shows.
    pub fn embed_font(&mut self, data: impl Into<Bytes>, index: u32) -> Result<FontId, BuildError> {
        self.fonts.push(BuiltFont::Embedded(FontEmbedder::new(data, index)?));
        Ok(FontId(self.fonts.len() - 1))
    }

    /// Adds one of the standard 14 fonts, which every reader has and which
    /// is not embedded. The Latin faces show text in WinAnsiEncoding, so a
    /// character outside it shows as `?`; Symbol and ZapfDingbats show
    /// each character below U+0100 as the code of the same number.
    pub fn standard_font(&mut self, font: StandardFont) -> FontId {
        self.fonts.push(BuiltFont::Standard(StandardText::new(font)));
        FontId(self.fonts.len() - 1)
    }

    /// The width of `text` shown in `font` at `size`, in points.
    #[must_use]
    pub fn text_width(&self, font: FontId, size: f32, text: &str) -> f32 {
        let ems = match &self.fonts[font.0] {
            BuiltFont::Embedded(embedder) => {
                #[expect(clippy::cast_possible_truncation, reason = "a text width in ems fits an f32")]
                let width = embedder.text_width(text) as f32;
                width
            }
            BuiltFont::Standard(standard) => standard.width(text),
        };
        ems * size
    }

    /// Adds a JPEG image, kept as it is: the reader decodes it. Gray, RGB
    /// and CMYK JPEGs are taken.
    pub fn jpeg_image(&mut self, data: impl Into<Bytes>) -> Result<ImageId, BuildError> {
        let data = data.into();
        let frame = read_jpeg_frame(&data).ok_or(BuildError::Image("no JPEG frame header"))?;
        let space: &[u8] = match frame.components {
            1 => b"DeviceGray",
            3 => b"DeviceRGB",
            4 => b"DeviceCMYK",
            _ => return Err(BuildError::Image("a JPEG of other than 1, 3 or 4 components")),
        };
        let mut dict = image_dict(u32::from(frame.width), u32::from(frame.height), space);
        dict.insert(b"Filter", Name::from(b"DCTDecode"));
        if frame.inverted {
            // Adobe writes CMYK JPEGs with every channel inverted.
            dict.insert(b"Decode", Object::Array([1, 0, 1, 0, 1, 0, 1, 0].map(Object::Integer).to_vec()));
        }
        Ok(self.add_image(Stream::new(dict, data)))
    }

    /// Adds an image of `width` by `height` pixels from 8-bit RGBA samples,
    /// row by row from the top, alpha not premultiplied. Alpha below 255
    /// anywhere gives the image a soft mask.
    pub fn rgba_image(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<ImageId, BuildError> {
        let pixels =
            usize::try_from(u64::from(width) * u64::from(height)).map_err(|_| BuildError::Image("too large"))?;
        if pixels.checked_mul(RGBA) != Some(rgba.len()) {
            return Err(BuildError::Image("RGBA samples that do not fill width by height"));
        }
        let rgb: Vec<u8> = rgba.as_chunks::<RGBA>().0.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
        let mut dict = image_dict(width, height, b"DeviceRGB");
        if rgba.as_chunks::<RGBA>().0.iter().any(|pixel| pixel[3] != u8::MAX) {
            let alpha: Vec<u8> = rgba.as_chunks::<RGBA>().0.iter().map(|pixel| pixel[3]).collect();
            let mask = flate_stream(image_dict(width, height, b"DeviceGray"), &alpha);
            dict.insert(b"SMask", Object::Reference(self.store.insert(Object::Stream(mask))));
        }
        Ok(self.add_image(flate_stream(dict, &rgb)))
    }

    /// Adds a page of `width` by `height` points at the end, and returns
    /// the builder that draws it.
    pub fn add_page(&mut self, width: f32, height: f32) -> PageBuilder<'_> {
        self.pages.push(PageDraft {
            fonts: BTreeSet::new(),
            images: BTreeSet::new(),
            links: Vec::new(),
            ops: Vec::new(),
            size: [width, height],
        });
        let index = self.pages.len() - 1;
        PageBuilder { builder: self, index }
    }

    /// The builder for the page at `index`, from 0, to draw more on it.
    pub fn page(&mut self, index: usize) -> Option<PageBuilder<'_>> {
        (index < self.pages.len()).then_some(PageBuilder { builder: self, index })
    }

    /// Adds an item to the end of the outline that opens the page at
    /// `page`, from 0.
    pub fn add_outline_item(&mut self, title: impl Into<String>, page: usize) {
        self.outline.push(OutlineEntry { page, title: title.into() });
    }

    /// Writes the fonts, cut down to the glyphs shown, the pages, their
    /// links and the outline, and returns the document, ready to save.
    pub fn finish(mut self) -> Result<Document, BuildError> {
        let page_ids: Vec<ObjectId> = self.pages.iter().map(|_| self.store.insert(Object::Null)).collect();
        let check = |page: usize| page_ids.get(page).copied().ok_or(BuildError::NoPage(page));
        let mut font_ids = Vec::with_capacity(self.fonts.len());
        for font in std::mem::take(&mut self.fonts) {
            font_ids.push(match font {
                BuiltFont::Embedded(embedder) => embedder.embed(&mut self.store)?,
                BuiltFont::Standard(standard) => self.store.insert(Object::Dictionary(standard.dictionary())),
            });
        }
        let root = self
            .store
            .catalog()?
            .as_dict()?
            .get(b"Pages")
            .and_then(Object::as_reference)
            .ok_or(BuildError::NoPage(0))?;
        for (draft, &id) in std::mem::take(&mut self.pages).iter().zip(&page_ids) {
            let mut annotations = Vec::with_capacity(draft.links.len());
            for link in &draft.links {
                let mut annotation = Dictionary::from_iter([
                    (Name::from(b"Type"), Object::Name(Name::from(b"Annot"))),
                    (Name::from(b"Subtype"), Object::Name(Name::from(b"Link"))),
                    (Name::from(b"Rect"), rect_array(&link.area)),
                    (Name::from(b"Border"), Object::Array(vec![Object::Integer(0); 3])),
                ]);
                match &link.target {
                    LinkTarget::Page(page) => annotation.insert(b"Dest", fit_destination(check(*page)?)),
                    LinkTarget::Uri(uri) => {
                        let action = Dictionary::from_iter([
                            (Name::from(b"S"), Object::Name(Name::from(b"URI"))),
                            (Name::from(b"URI"), Object::String(PdfString::literal(uri.clone().into_bytes()))),
                        ]);
                        annotation.insert(b"A", Object::Dictionary(action));
                    }
                }
                annotations.push(Object::Reference(self.store.insert(Object::Dictionary(annotation))));
            }
            let contents = Stream::new(Dictionary::new(), write_ops(&draft.ops));
            let contents = self.store.insert(Object::Stream(contents));
            let fonts: Dictionary =
                draft.fonts.iter().map(|font| (font_name(*font), Object::Reference(font_ids[font.0]))).collect();
            let images: Dictionary = draft
                .images
                .iter()
                .map(|image| (image_name(*image), Object::Reference(self.images[image.0])))
                .collect();
            let mut resources = Dictionary::new();
            if !fonts.is_empty() {
                resources.insert(b"Font", Object::Dictionary(fonts));
            }
            if !images.is_empty() {
                resources.insert(b"XObject", Object::Dictionary(images));
            }
            let [width, height] = draft.size;
            let mut page = Dictionary::from_iter([
                (Name::from(b"Type"), Object::Name(Name::from(b"Page"))),
                (Name::from(b"Parent"), Object::Reference(root)),
                (
                    Name::from(b"MediaBox"),
                    Object::Array([0.0, 0.0, width, height].map(|n| Object::Real(f64::from(n))).to_vec()),
                ),
                (Name::from(b"Resources"), Object::Dictionary(resources)),
                (Name::from(b"Contents"), Object::Reference(contents)),
            ]);
            if !annotations.is_empty() {
                page.insert(b"Annots", Object::Array(annotations));
            }
            self.store.update(id, Object::Dictionary(page));
        }
        let mut tree = self.store.get(root)?.as_dict()?.clone();
        tree.insert(b"Kids", Object::Array(page_ids.iter().copied().map(Object::Reference).collect()));
        tree.insert(b"Count", i64::try_from(page_ids.len()).unwrap_or(i64::MAX));
        self.store.update(root, Object::Dictionary(tree));
        let entries = std::mem::take(&mut self.outline);
        if !entries.is_empty() {
            let targets = entries.iter().map(|entry| check(entry.page)).collect::<Result<Vec<_>, _>>()?;
            self.write_outline(&entries, &targets)?;
        }
        Ok(Document::from_store(self.store))
    }

    fn add_image(&mut self, stream: Stream) -> ImageId {
        self.images.push(self.store.insert(Object::Stream(stream)));
        ImageId(self.images.len() - 1)
    }

    /// Writes `entries` as the catalog's `/Outlines`, each opening its page
    /// in `targets`.
    fn write_outline(&mut self, entries: &[OutlineEntry], targets: &[ObjectId]) -> Result<(), BuildError> {
        let root = self.store.insert(Object::Null);
        let ids: Vec<ObjectId> = entries.iter().map(|_| self.store.insert(Object::Null)).collect();
        for (index, (entry, &id)) in entries.iter().zip(&ids).enumerate() {
            let mut item = Dictionary::from_iter([
                (Name::from(b"Title"), Object::String(encode_text(&entry.title))),
                (Name::from(b"Parent"), Object::Reference(root)),
                (Name::from(b"Dest"), fit_destination(targets[index])),
            ]);
            if let Some(previous) = index.checked_sub(1) {
                item.insert(b"Prev", Object::Reference(ids[previous]));
            }
            if let Some(&next) = ids.get(index + 1) {
                item.insert(b"Next", Object::Reference(next));
            }
            self.store.update(id, Object::Dictionary(item));
        }
        let outlines = Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Outlines"))),
            (Name::from(b"First"), Object::Reference(ids[0])),
            (Name::from(b"Last"), Object::Reference(ids[ids.len() - 1])),
            (Name::from(b"Count"), Object::Integer(i64::try_from(ids.len()).unwrap_or(i64::MAX))),
        ]);
        self.store.update(root, Object::Dictionary(outlines));
        let catalog_id =
            self.store.trailer().get(b"Root").and_then(Object::as_reference).ok_or(BuildError::NoPage(0))?;
        let mut catalog = self.store.get(catalog_id)?.as_dict()?.clone();
        catalog.insert(b"Outlines", Object::Reference(root));
        self.store.update(catalog_id, Object::Dictionary(catalog));
        Ok(())
    }
}

// ========================================================================
// PageBuilder
// ========================================================================

impl PageBuilder<'_> {
    /// The page's index in the document, from 0.
    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }

    /// Saves the graphics state, to restore with [`restore`](Self::restore).
    pub fn save(&mut self) -> &mut Self {
        self.push(Op::SaveState)
    }

    /// Restores the graphics state last saved.
    pub fn restore(&mut self) -> &mut Self {
        self.push(Op::RestoreState)
    }

    /// Maps what is drawn next through `[a b c d e f]`.
    pub fn transform(&mut self, matrix: [f32; 6]) -> &mut Self {
        self.push(Op::ConcatMatrix(Transform {
            a: matrix[0],
            b: matrix[1],
            c: matrix[2],
            d: matrix[3],
            e: matrix[4],
            f: matrix[5],
        }))
    }

    /// Fills with the RGB color `[r, g, b]`, each from 0 to 1.
    pub fn fill_rgb(&mut self, rgb: [f32; 3]) -> &mut Self {
        self.push(Op::SetFillRgb(rgb))
    }

    /// Strokes with the RGB color `[r, g, b]`, each from 0 to 1.
    pub fn stroke_rgb(&mut self, rgb: [f32; 3]) -> &mut Self {
        self.push(Op::SetStrokeRgb(rgb))
    }

    /// Strokes lines `width` points wide.
    pub fn line_width(&mut self, width: f32) -> &mut Self {
        self.push(Op::SetLineWidth(width))
    }

    /// Starts a subpath at `(x, y)`.
    pub fn move_to(&mut self, x: f32, y: f32) -> &mut Self {
        self.push(Op::MoveTo(Point { x, y }))
    }

    /// Adds a line to `(x, y)`.
    pub fn line_to(&mut self, x: f32, y: f32) -> &mut Self {
        self.push(Op::LineTo(Point { x, y }))
    }

    /// Adds a cubic Bézier curve through two control points to `end`.
    pub fn curve_to(&mut self, control1: [f32; 2], control2: [f32; 2], end: [f32; 2]) -> &mut Self {
        let point = |[x, y]: [f32; 2]| Point { x, y };
        self.push(Op::CurveTo(Curve { control1: point(control1), control2: point(control2), end: point(end) }))
    }

    /// Closes the subpath with a line to its start.
    pub fn close_path(&mut self) -> &mut Self {
        self.push(Op::ClosePath)
    }

    /// Adds a rectangle with its bottom-left corner at `(x, y)`.
    pub fn rect(&mut self, x: f32, y: f32, width: f32, height: f32) -> &mut Self {
        self.push(Op::AppendRectangle(Rectangle { height, width, x, y }))
    }

    /// Fills the path, nonzero winding.
    pub fn fill(&mut self) -> &mut Self {
        self.push(Op::FillNonZero)
    }

    /// Strokes the path.
    pub fn stroke(&mut self) -> &mut Self {
        self.push(Op::Stroke)
    }

    /// Fills the path, nonzero winding, then strokes it.
    pub fn fill_and_stroke(&mut self) -> &mut Self {
        self.push(Op::FillStrokeNonZero)
    }

    /// Shows `text` in `font` at `size` points, its baseline starting at
    /// `(x, y)`, in the fill color. Text in an embedded font is shaped:
    /// kerned, with ligatures, and with its glyphs placed as the font's
    /// layout tables say for its script.
    pub fn text(&mut self, font: FontId, size: f32, x: f32, y: f32, text: &str) -> &mut Self {
        let shown = match &mut self.builder.fonts[font.0] {
            BuiltFont::Embedded(embedder) => embedder.shape(text, size).ops,
            BuiltFont::Standard(standard) => {
                vec![Op::ShowText(standard.encode(text))]
            }
        };
        let page = &mut self.builder.pages[self.index];
        page.fonts.insert(font);
        page.ops.extend([
            Op::BeginText,
            Op::SetFont(FontSelection { name: font_name(font), size }),
            Op::MoveText(Point { x, y }),
        ]);
        page.ops.extend(shown);
        page.ops.push(Op::EndText);
        self
    }

    /// Draws `image` filling the rectangle with its bottom-left corner at
    /// `(x, y)`.
    pub fn image(&mut self, image: ImageId, x: f32, y: f32, width: f32, height: f32) -> &mut Self {
        let page = &mut self.builder.pages[self.index];
        page.images.insert(image);
        page.ops.extend([
            Op::SaveState,
            Op::ConcatMatrix(Transform { a: width, b: 0.0, c: 0.0, d: height, e: x, f: y }),
            Op::InvokeXObject(image_name(image)),
            Op::RestoreState,
        ]);
        self
    }

    /// Makes the rectangle with its bottom-left corner at `(x, y)` a link
    /// that opens `uri`.
    pub fn link_uri(&mut self, x: f32, y: f32, width: f32, height: f32, uri: impl Into<String>) -> &mut Self {
        let area = Rectangle { height, width, x, y };
        self.builder.pages[self.index].links.push(LinkDraft { area, target: LinkTarget::Uri(uri.into()) });
        self
    }

    /// Makes the rectangle with its bottom-left corner at `(x, y)` a link
    /// to the page at `page`, from 0; the page may be added later.
    pub fn link_page(&mut self, x: f32, y: f32, width: f32, height: f32, page: usize) -> &mut Self {
        let area = Rectangle { height, width, x, y };
        self.builder.pages[self.index].links.push(LinkDraft { area, target: LinkTarget::Page(page) });
        self
    }

    fn push(&mut self, op: Op) -> &mut Self {
        self.builder.pages[self.index].ops.push(op);
        self
    }
}

// ========================================================================
// Writing
// ========================================================================

fn font_name(font: FontId) -> Name {
    Name::from(format!("F{}", font.0).into_bytes())
}

fn image_name(image: ImageId) -> Name {
    Name::from(format!("Im{}", image.0).into_bytes())
}

fn rect_array(area: &Rectangle) -> Object {
    let corners = [area.x, area.y, area.x + area.width, area.y + area.height];
    Object::Array(corners.map(|n| Object::Real(f64::from(n))).to_vec())
}

/// A destination that shows the whole of `page`.
fn fit_destination(page: ObjectId) -> Object {
    Object::Array(vec![Object::Reference(page), Object::Name(Name::from(b"Fit"))])
}

/// An image XObject's dictionary, without its filter.
fn image_dict(width: u32, height: u32, space: &[u8]) -> Dictionary {
    Dictionary::from_iter([
        (Name::from(b"Type"), Object::Name(Name::from(b"XObject"))),
        (Name::from(b"Subtype"), Object::Name(Name::from(b"Image"))),
        (Name::from(b"Width"), Object::Integer(i64::from(width))),
        (Name::from(b"Height"), Object::Integer(i64::from(height))),
        (Name::from(b"ColorSpace"), Object::Name(Name::from(space))),
        (Name::from(b"BitsPerComponent"), Object::Integer(8)),
    ])
}

fn flate_stream(mut dict: Dictionary, data: &[u8]) -> Stream {
    dict.insert(b"Filter", Name::from(b"FlateDecode"));
    Stream::new(dict, compress_to_vec_zlib(data, FLATE_LEVEL))
}

/// The size and components a JPEG's frame header gives, and whether an
/// Adobe marker before it says CMYK is stored inverted.
fn read_jpeg_frame(data: &[u8]) -> Option<JpegFrame> {
    let mut rest = data.strip_prefix(&JPEG_START)?;
    let mut adobe = false;
    loop {
        let skip = rest.iter().position(|&byte| byte != MARKER_PREFIX)?;
        if skip == 0 {
            return None;
        }
        let marker = rest[skip];
        rest = &rest[skip + 1..];
        if (FIRST_RESTART..=LAST_RESTART).contains(&marker) {
            continue;
        }
        let length = usize::from(u16::from_be_bytes([*rest.first()?, *rest.get(1)?]));
        let segment = rest.get(2..length)?;
        if (FIRST_FRAME..=LAST_FRAME).contains(&marker) && !NOT_FRAMES.contains(&marker) {
            let &[_, h1, h0, w1, w0, components, ..] = segment else { return None };
            return Some(JpegFrame {
                components,
                height: u16::from_be_bytes([h1, h0]),
                inverted: adobe && components == 4,
                width: u16::from_be_bytes([w1, w0]),
            });
        }
        adobe |= marker == APP14 && segment.starts_with(ADOBE);
        rest = &rest[length..];
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::core::model::{Target, embedded_files, links, outline, pages};
    use crate::internal::core::write::{SaveMode, SaveOptions};

    const FONT: &[u8] = include_bytes!("../../../tests/fonts/NotoSansAscii.ttf");
    const DEVANAGARI: &[u8] = include_bytes!("../../../tests/fonts/NotoSansDevanagariFew.ttf");

    /// Saves `document` and opens the file again, as a reader would.
    fn reopened(document: &Document) -> Document {
        let file = document.save(SaveMode::FullRewrite, &SaveOptions::default()).unwrap();
        Document::from_bytes(file, crate::internal::core::store::OpenOptions::default()).unwrap()
    }

    #[test]
    fn test_shaped_text_whose_glyphs_are_reordered_extracts_in_reading_order() {
        let mut builder = DocumentBuilder::new();
        let font = builder.embed_font(DEVANAGARI.to_vec(), 0).unwrap();
        builder.add_page(200.0, 100.0).text(font, 12.0, 10.0, 50.0, "कि क्ष");
        let document = reopened(&builder.finish().unwrap());
        let page = &pages(document.store()).unwrap()[0];
        // The vowel sign is drawn first; the `/ActualText` span puts it
        // back after its consonant.
        assert_eq!(document.page_text(page).unwrap().plain_text().trim(), "कि क्ष");
    }

    #[test]
    fn test_built_document_reads_back_with_its_text_links_and_outline() {
        let mut builder = DocumentBuilder::new();
        let embedded = builder.embed_font(FONT.to_vec(), 0).unwrap();
        let helvetica = builder.standard_font(StandardFont::Helvetica);
        builder.add_page(200.0, 100.0).text(embedded, 12.0, 10.0, 50.0, "Hello").link_page(0.0, 0.0, 50.0, 20.0, 1);
        builder.add_page(200.0, 100.0).text(helvetica, 12.0, 10.0, 50.0, "café").link_uri(
            0.0,
            0.0,
            50.0,
            20.0,
            "https://example.com",
        );
        builder.add_outline_item("Second", 1);
        let document = reopened(&builder.finish().unwrap());
        let read = pages(document.store()).unwrap();
        assert_eq!(read.len(), 2);
        // Both fonts extract back to the text shown.
        for (index, expected) in ["Hello", "café"].into_iter().enumerate() {
            let text = document.page_text(&read[index]).unwrap();
            assert_eq!(text.plain_text().trim(), expected);
        }
        let first = links(document.store(), &read[0]).unwrap();
        assert!(matches!(&first[0].target, Some(Target::Destination(_))));
        let second = links(document.store(), &read[1]).unwrap();
        assert!(matches!(&second[0].target, Some(Target::Uri(uri)) if uri == "https://example.com"));
        let items = outline(document.store()).unwrap();
        assert_eq!(items[0].title, "Second");
        assert_eq!(embedded_files(document.store()).unwrap(), []);
    }

    #[test]
    fn test_standard_font_measures_with_its_widths_and_encodes_win_ansi() {
        let mut builder = DocumentBuilder::new();
        let helvetica = builder.standard_font(StandardFont::Helvetica);
        // Helvetica's "A" is 667 thousandths of an em wide.
        assert!((builder.text_width(helvetica, 10.0, "AA") - 13.34).abs() < 1e-3);
        let BuiltFont::Standard(standard) = &builder.fonts[helvetica.0] else { unreachable!() };
        assert_eq!(standard.encode("é€日").bytes, [0xE9, 0x80, b'?'][..]);
    }

    #[test]
    fn test_rgba_image_gets_a_soft_mask_only_when_it_has_alpha() {
        let mut builder = DocumentBuilder::new();
        let opaque = builder.rgba_image(1, 1, &[255, 0, 0, 255]).unwrap();
        let clear = builder.rgba_image(1, 1, &[255, 0, 0, 128]).unwrap();
        assert!(builder.rgba_image(2, 1, &[0; 4]).is_err());
        let has_mask = |image: ImageId| {
            builder.store.get(builder.images[image.0]).unwrap().as_stream().unwrap().dict.get(b"SMask").is_some()
        };
        assert_eq!((has_mask(opaque), has_mask(clear)), (false, true));
    }

    #[test]
    fn test_jpeg_frame_reads_size_components_and_adobe_inversion() {
        // SOI, an Adobe APP14, then a baseline frame of 3 by 2, 4 components.
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, APP14, 0x00, 0x0E];
        jpeg.extend(b"Adobe\0\x64\0\0\0\0\x02");
        jpeg.extend([0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x02, 0x00, 0x03, 0x04, 0, 0, 0]);
        let frame = read_jpeg_frame(&jpeg).unwrap();
        assert_eq!((frame.width, frame.height, frame.components, frame.inverted), (3, 2, 4, true));
        assert!(read_jpeg_frame(b"not a jpeg").is_none());
    }

    #[test]
    fn test_link_to_a_missing_page_fails_the_build() {
        let mut builder = DocumentBuilder::new();
        builder.add_page(10.0, 10.0).link_page(0.0, 0.0, 5.0, 5.0, 3);
        assert!(matches!(builder.finish(), Err(BuildError::NoPage(3))));
    }
}
