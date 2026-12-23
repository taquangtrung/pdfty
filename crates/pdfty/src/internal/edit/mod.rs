//! Creates content: new documents, and fonts embedded cut down to the
//! glyphs used.
//!
//! [`DocumentBuilder`] makes a document page by page. [`FontEmbedder`]
//! takes a TrueType or OpenType font, turns text into the codes a content
//! stream shows, and writes the font into a document as a Type 0 font
//! holding only the glyphs those codes used.

pub mod annotations;
pub mod builder;
pub mod font;
pub mod forms;
mod paint;
mod standard_text;

pub use annotations::{
    AnnotationKind, FreeText, NewAnnotation, Stamp, add_annotation, set_annotation_color, set_annotation_contents,
    update_appearance,
};
pub use builder::{BuildError, DocumentBuilder, FontId, ImageId, PageBuilder};
pub use font::{FontEmbedder, FontError, ShapedText};
pub use forms::{FormError, flatten_form, set_field_value};
