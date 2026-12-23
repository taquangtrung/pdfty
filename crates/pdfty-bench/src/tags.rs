//! The features a page uses, so every failing page says what it needs.
//!
//! Two sources agree on them. A device draws the page once with pdfty's
//! interpreter and notes what it is asked to paint: a shading, a pattern's
//! cell, a transparency group. And a walk of the page's resources, bounded
//! like every walk over a file, finds what the device is not told: an
//! image's filter, a font's kind, a spot ink, an annotation.

use std::collections::HashSet;
use std::ops::ControlFlow;

use pdfty::device::{Device, FillShading, Group, ShowGlyph, TileStart, draw_page};
use pdfty::model::Page;
use pdfty::ops::Transform;
use pdfty::{Dictionary, Object, ObjectId, Store};

// ========================================================================
// Constants
// ========================================================================

/// The most objects one walk reads, so a file of chained resources costs
/// bounded time.
const MAX_VISITED: usize = 20_000;
/// Below this, a fill or stroke is partly transparent.
const OPAQUE: f64 = 1.0;
/// The family name of a Lab color space.
const LAB: &[u8] = b"Lab";
/// The image filters the comparison keeps apart, each with its tag.
const IMAGE_FILTERS: [(&[u8], Tag); 3] =
    [(b"CCITTFaxDecode", Tag::CcittImages), (b"JBIG2Decode", Tag::Jbig2Images), (b"JPXDecode", Tag::Jpeg2000)];

// ========================================================================
// Data Structures
// ========================================================================

/// A feature of a page that drawing gets wrong somewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Tag {
    Annotations,
    CcittImages,
    CidFonts,
    Jbig2Images,
    Jpeg2000,
    LabColor,
    Patterns,
    Shadings,
    SpotInks,
    SubstituteFonts,
    Transparency,
    Type3Fonts,
}

/// Draws a page and notes what the interpreter paints.
#[derive(Debug, Default)]
struct TagDevice {
    tags: HashSet<Tag>,
}

/// Reads a page's resources and notes what they hold.
struct Walk<'a> {
    queue: Vec<Object>,
    store: &'a Store,
    tags: HashSet<Tag>,
    visited: HashSet<ObjectId>,
}

// ========================================================================
// Tag
// ========================================================================

impl Tag {
    pub(crate) const ALL: [Self; 12] = [
        Self::Annotations,
        Self::CcittImages,
        Self::CidFonts,
        Self::Jbig2Images,
        Self::Jpeg2000,
        Self::LabColor,
        Self::Patterns,
        Self::Shadings,
        Self::SpotInks,
        Self::SubstituteFonts,
        Self::Transparency,
        Self::Type3Fonts,
    ];

    /// The feature as a report names it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Annotations => "annotations",
            Self::CcittImages => "CCITT images",
            Self::CidFonts => "CID fonts",
            Self::Jbig2Images => "JBIG2 images",
            Self::Jpeg2000 => "JPEG 2000",
            Self::LabColor => "Lab color",
            Self::Patterns => "patterns",
            Self::Shadings => "shadings",
            Self::SpotInks => "spot inks",
            Self::SubstituteFonts => "substitute fonts",
            Self::Transparency => "transparency",
            Self::Type3Fonts => "Type 3 fonts",
        }
    }

    /// The tag a child prints, which is its `Debug` name.
    fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tag| format!("{tag:?}") == text)
    }
}

/// The tags of a child's comma-separated list, unknown ones left out.
pub(crate) fn parse_list(text: &str) -> Vec<Tag> {
    text.split(',').filter_map(Tag::parse).collect()
}

/// The features page `page` of the file in `store` uses, sorted.
pub(crate) fn page_tags(store: &Store, page: &Page) -> Vec<Tag> {
    let mut device = TagDevice::default();
    let _ = draw_page(store, page, Transform::IDENTITY, &mut device);
    let mut walk = Walk { queue: Vec::new(), store, tags: device.tags, visited: HashSet::new() };
    walk.push_dictionary(&page.dict);
    walk.run();
    let mut tags: Vec<Tag> = walk.tags.into_iter().collect();
    tags.sort();
    tags
}

// ========================================================================
// TagDevice
// ========================================================================

impl Device for TagDevice {
    /// Says yes, so the interpreter reports the cell instead of drawing it
    /// at every tile without a word.
    fn begin_tile(&mut self, _start: &TileStart) -> bool {
        self.tags.insert(Tag::Patterns);
        true
    }

    fn fill_shading(&mut self, _fill: &FillShading<'_>) -> ControlFlow<()> {
        self.tags.insert(Tag::Shadings);
        ControlFlow::Continue(())
    }

    fn push_group(&mut self, _group: &Group) {
        self.tags.insert(Tag::Transparency);
    }

    /// Says yes, so every glyph comes with its font and says whether the
    /// file embeds it.
    fn supports_glyphs(&self) -> bool {
        true
    }

    fn show_glyph(&mut self, glyph: &ShowGlyph<'_>) -> ControlFlow<()> {
        if glyph.font.is_substitute() {
            self.tags.insert(Tag::SubstituteFonts);
        }
        ControlFlow::Continue(())
    }
}

// ========================================================================
// Walk
// ========================================================================

impl Walk<'_> {
    /// Queues `dict` itself, to be read first.
    fn push_dictionary(&mut self, dict: &Dictionary) {
        self.queue.push(Object::Dictionary(dict.clone()));
    }

    /// Queues the value of `key` in `dict`, resolved, when there is one.
    fn push_key(&mut self, dict: &Dictionary, key: &[u8]) {
        self.queue.extend(self.value(dict, key));
    }

    /// The value of `key` in `dict`, resolved.
    fn value(&self, dict: &Dictionary, key: &[u8]) -> Option<Object> {
        self.store.get_key(dict, key).ok().flatten().map(|value| {
            let object: &Object = &value;
            object.clone()
        })
    }

    /// Reads everything queued, up to [`MAX_VISITED`] objects.
    fn run(&mut self) {
        while let Some(object) = self.queue.pop() {
            match object {
                Object::Reference(id) => {
                    if self.visited.len() < MAX_VISITED
                        && self.visited.insert(id)
                        && let Ok(found) = self.store.get(id)
                    {
                        self.queue.push(found.as_ref().clone());
                    }
                }
                Object::Dictionary(dict) => self.inspect(&dict),
                Object::Stream(stream) => self.inspect(&stream.dict),
                Object::Array(items) => {
                    self.color_space(Some(Object::Array(items.clone())));
                    self.queue.extend(items);
                }
                _ => {}
            }
        }
    }

    /// Notes what `dict` declares and queues what it refers to.
    fn inspect(&mut self, dict: &Dictionary) {
        let name = |key: &[u8]| dict.get(key).and_then(|value| value.as_name().ok());
        match name(b"Subtype") {
            Some(b"Type3") => {
                self.tags.insert(Tag::Type3Fonts);
            }
            Some(b"Type0") => {
                self.tags.insert(Tag::CidFonts);
            }
            _ => {}
        }
        if let Some(filter) = self.value(dict, b"Filter") {
            for (name, tag) in IMAGE_FILTERS {
                if names(&filter, name) {
                    self.tags.insert(tag);
                }
            }
        }
        if dict.get(b"ShadingType").is_some() {
            self.tags.insert(Tag::Shadings);
        }
        if dict.get(b"PatternType").is_some() {
            self.tags.insert(Tag::Patterns);
        }
        let group = self.value(dict, b"Group");
        if group
            .as_ref()
            .and_then(|group| group.as_dict().ok())
            .and_then(|group| group.get(b"S"))
            .and_then(|value| value.as_name().ok())
            == Some(b"Transparency")
        {
            self.tags.insert(Tag::Transparency);
        }
        self.queue.extend(group);
        let soft_mask = self.value(dict, b"SMask").is_some_and(|mask| !names(&mask, b"None"));
        let blend = name(b"BM").is_some_and(|blend| blend != b"Normal");
        let faint = [b"ca".as_slice(), b"CA"]
            .iter()
            .any(|key| dict.get(key).and_then(|value| value.as_number().ok()).is_some_and(|alpha| alpha < OPAQUE));
        if soft_mask || blend || faint {
            self.tags.insert(Tag::Transparency);
        }
        self.color_space(self.value(dict, b"ColorSpace"));
        if matches!(self.value(dict, b"Annots"), Some(Object::Array(annots)) if !annots.is_empty()) {
            self.tags.insert(Tag::Annotations);
        }
        for key in [b"Resources".as_slice(), b"Group", b"Annots"] {
            self.push_key(dict, key);
        }
        for key in [b"XObject".as_slice(), b"Font", b"Shading", b"Pattern", b"ExtGState", b"ColorSpace"] {
            // A resource dictionary's values are what it holds; a name or
            // an array is a color space or a pattern named directly.
            match self.value(dict, key) {
                Some(Object::Dictionary(entries)) => self.queue.extend(entries.iter().map(|(_, value)| value.clone())),
                Some(other) => self.queue.push(other),
                None => {}
            }
        }
    }

    /// A color space that mixes inks of its own, one in Lab, or an array
    /// that holds either.
    fn color_space(&mut self, space: Option<Object>) {
        match space {
            Some(Object::Name(family)) if is_spot(family.as_bytes()) => {
                self.tags.insert(Tag::SpotInks);
            }
            Some(Object::Name(family)) if family.as_bytes() == LAB => {
                self.tags.insert(Tag::LabColor);
            }
            Some(Object::Array(family))
                if family.first().and_then(|value| value.as_name().ok()).is_some_and(is_spot) =>
            {
                self.tags.insert(Tag::SpotInks);
            }
            Some(Object::Array(family))
                if family.first().and_then(|value| value.as_name().ok()).is_some_and(|family| family == LAB) =>
            {
                self.tags.insert(Tag::LabColor);
            }
            _ => {}
        }
    }
}

/// Whether `object` is the name `wanted`, or an array of names holding it.
fn names(object: &Object, wanted: &[u8]) -> bool {
    match object {
        Object::Name(name) => name.as_bytes() == wanted,
        Object::Array(items) => items.iter().any(|item| item.as_name().is_ok_and(|name| name == wanted)),
        _ => false,
    }
}

/// Whether a color space family mixes inks of its own.
fn is_spot(family: &[u8]) -> bool {
    family == b"Separation" || family == b"DeviceN"
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn tags_of(source: &[u8]) -> HashSet<Tag> {
        let store = Store::open(bytes::Bytes::copy_from_slice(source), pdfty::OpenOptions::default()).unwrap();
        let mut walk = Walk { queue: Vec::new(), store: &store, tags: HashSet::new(), visited: HashSet::new() };
        let page = pdfty::model::page(&store, 0).unwrap().unwrap();
        walk.push_dictionary(&page.dict);
        walk.run();
        walk.tags
    }

    /// A one-page file whose page holds `resources`, with `objects` as the
    /// indirect objects after it, numbered from 4.
    fn pdf_with(resources: &str, objects: &[&str]) -> Vec<u8> {
        pdf_document(
            format!("<</Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources {resources}>>"),
            objects.iter().copied(),
        )
    }

    /// Like [`pdf_with`], with a content stream of `content` as object 4;
    /// `objects` are numbered from 5.
    fn pdf_showing(content: &str, resources: &str, objects: &[&str]) -> Vec<u8> {
        let page =
            format!("<</Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources {resources} /Contents 4 0 R>>");
        let stream = format!("<</Length {}>>\nstream\n{content}\nendstream", content.len());
        pdf_document(page, std::iter::once(stream.as_str()).chain(objects.iter().copied()))
    }

    /// A one-page file of `page` and the indirect objects after it.
    fn pdf_document<'a>(page: String, objects: impl Iterator<Item = &'a str>) -> Vec<u8> {
        let mut bodies = vec![
            "<</Type /Catalog /Pages 2 0 R>>".to_owned(),
            "<</Type /Pages /Kids [3 0 R] /Count 1>>".to_owned(),
            page,
        ];
        bodies.extend(objects.map(ToString::to_string));
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in bodies.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", bodies.len() + 1).as_bytes());
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<</Size {} /Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n", bodies.len() + 1).as_bytes(),
        );
        out
    }

    #[test]
    fn test_walk_finds_what_the_resources_hold() {
        let tags = tags_of(&pdf_with(
            "<</XObject <</Im0 4 0 R>> /Font <</F0 5 0 R /F1 7 0 R>>>>",
            &[
                "<</Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /ColorSpace /DeviceGray /Filter /JPXDecode /Length 0>>\nstream\n\nendstream",
                "<</Type /Font /Subtype /Type0 /BaseFont /Fake /Encoding /Identity-H /DescendantFonts [6 0 R]>>",
                "<</Type /Font /Subtype /CIDFontType2 /BaseFont /Fake /CIDSystemInfo <</Registry (Adobe) /Ordering (Identity) /Supplement 0>>>>",
                "<</Type /Font /Subtype /Type3 /FontBBox [0 0 1 1] /FontMatrix [1 0 0 1 0 0] /CharProcs <<>>>>",
            ],
        ));
        assert_eq!(tags, HashSet::from([Tag::Jpeg2000, Tag::CidFonts, Tag::Type3Fonts]));
    }

    #[test]
    fn test_walk_tags_image_filters_and_lab_color() {
        let tags = tags_of(&pdf_with(
            "<</XObject <</Im0 4 0 R /Im1 5 0 R /Im2 6 0 R>> /CS0 [/Lab << /WhitePoint [1 1 1]>>]>>",
            &[
                "<</Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 1 /ColorSpace /DeviceGray /Filter /CCITTFaxDecode /Length 0>>\nstream\n\nendstream",
                "<</Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 1 /ColorSpace /DeviceGray /Filter [/ASCII85Decode /JBIG2Decode] /Length 0>>\nstream\n\nendstream",
                "<</Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /ColorSpace 7 0 R /Length 0>>\nstream\n\nendstream",
                "[/Lab << /WhitePoint [1 1 1]>>]",
            ],
        ));
        assert_eq!(tags, HashSet::from([Tag::CcittImages, Tag::Jbig2Images, Tag::LabColor]));
    }

    #[test]
    fn test_walk_follows_resources_into_forms_and_sees_transparency() {
        let form = "<</Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group <</S /Transparency /CS /DeviceRGB>> /Resources <</ColorSpace <</CS0 5 0 R>> /ExtGState <</GS0 <</ca 0.5 /BM /Multiply /SMask <</S /Luminosity /G 6 0 R>>>>>> /Shading <</Sh0 <</ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 1 1] /Function 7 0 R>>>> /Length 0>>\nstream\n\nendstream";
        let tags = tags_of(&pdf_with(
            "<</XObject <</Fm0 4 0 R>> /Pattern <</P0 8 0 R>>>>",
            &[
                form,
                "[/Separation /Spot /DeviceGray 7 0 R]",
                "<</Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group <</S /Transparency /CS /DeviceGray>> /Length 0>>\nstream\n\nendstream",
                "<</FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1>>",
                "<</Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Resources <<>> /Length 0>>\nstream\n\nendstream",
            ],
        ));
        assert_eq!(tags, HashSet::from([Tag::Transparency, Tag::SpotInks, Tag::Shadings, Tag::Patterns]));
        assert!(!tags.contains(&Tag::Annotations));
    }

    #[test]
    fn test_a_page_with_plain_resources_has_no_tag() {
        let tags = tags_of(&pdf_with(
            "<</Font <</F1 4 0 R>> /ColorSpace /DeviceRGB>>",
            &["<</Type /Font /Subtype /Type1 /BaseFont /Helvetica>>"],
        ));
        assert!(tags.is_empty());
    }

    /// The features of the first page as the comparison tags it: drawn, then
    /// its resources walked.
    fn tags_drawn(source: &[u8]) -> HashSet<Tag> {
        let store = Store::open(bytes::Bytes::copy_from_slice(source), pdfty::OpenOptions::default()).unwrap();
        let page = pdfty::model::page(&store, 0).unwrap().unwrap();
        HashSet::from_iter(page_tags(&store, &page))
    }

    #[test]
    fn test_text_in_a_font_the_file_does_not_embed_is_tagged() {
        let unembedded = pdf_showing(
            "BT /F1 12 Tf 10 10 Td (x) Tj ET",
            "<</Font <</F1 5 0 R>>>>",
            &["<</Type /Font /Subtype /Type1 /BaseFont /Helvetica>>"],
        );
        assert!(tags_drawn(&unembedded).contains(&Tag::SubstituteFonts));
        // A Type 3 font is drawn by its own procedures: never a substitute.
        let type3 = pdf_showing(
            "BT /F3 12 Tf 10 10 Td (a) Tj ET",
            "<</Font <</F3 5 0 R>>>>",
            &[
                "<</Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs <</a 6 0 R>> /Encoding <</Type /Encoding /Differences [97 /a]>> /FirstChar 97 /Widths [1000] /Resources <<>>>>",
                "<</Length 0>>\nstream\n\nendstream",
            ],
        );
        let tags = tags_drawn(&type3);
        assert!(tags.contains(&Tag::Type3Fonts));
        assert!(!tags.contains(&Tag::SubstituteFonts));
    }
}
