//! pdfty reads, renders, extracts text from, edits and writes PDFs in pure Rust.
//!
//! Start from [`Document`]: open a file, read its pages, extract their
//! text, draw them, and save. The modules below it hold the rest, by
//! task.
//!
//! ```no_run
//! use pdfty::write::{SaveMode, SaveOptions};
//! use pdfty::Document;
//!
//! let document = Document::open("in.pdf")?;
//! println!("{} pages", document.page_count()?);
//! let rewritten = document.save(SaveMode::FullRewrite, &SaveOptions::default())?;
//! std::fs::write("out.pdf", rewritten)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Everything public here is covered by semantic versioning: the modules
//! below re-export, item by item, the stable parts of the implementation.
//!
//! The features `content` (text extraction, the `Device` trait and what
//! it receives), `render` (drawing to pixels), `standard-fonts` and
//! `codecs` (JPEG 2000, JBIG2 and CCITT images) and `cjk-cmaps` (Adobe's
//! predefined CJK CMaps) switch on the heavier parts, and `edit` (new
//! documents, and fonts embedded and subset) the layer that creates
//! content; it turns on `content`.
//! `render` turns on `content` and `standard-fonts`, since drawing needs
//! both.

mod document;
mod internal;

#[cfg(feature = "content")]
pub use crate::internal::content::interp::Device;
pub use crate::internal::core::crypt::{SecurityHandler, StandardHandler};
pub use crate::internal::core::error::{Error, Result, Warning};
pub use crate::internal::core::limits::Limits;
pub use crate::internal::core::model::{Page, Rect};
pub use crate::internal::core::source::{CountingSource, DataSource, FileSource};
pub use crate::internal::core::store::{OpenOptions, Resolved, Store};
pub use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString, Stream, StringFormat};
pub use document::Document;

// Reading, editing and saving the file

/// Why an operation failed, in detail, and what a lenient read warned of.
pub mod error {
    pub use crate::internal::core::error::{
        EncryptionError, Error, FilterError, FilterFailure, ImageError, LimitExceeded, LimitKind, PageEditError,
        PageOutOfRange, Result, SampleLayout, StreamPastSize, SyntaxError, Warning, WrongType, XrefError,
    };
}

/// Decoding a stream's data through its filters.
pub mod filter {
    pub use crate::internal::core::filter::{Decoded, Filter, FilterStep, decode, filter_steps};
}

/// Pages, the outline, links, destinations, page labels, metadata,
/// embedded files and portfolios: reading the document structure, and
/// editing pages, metadata and embedded files.
pub mod model {
    pub use crate::internal::core::model::{
        Annotation, DIRECT_PAGE, Destination, EmbeddedFile, FieldKind, FontSource, FormField, LabelStyle, Link,
        Metadata, MissingFont, OutlineItem, Page, PageLabelRange, Portfolio, PortfolioView, Rect, StandardFont, Target,
        View, Xyz, add_embedded_file, annotations, append_pages, decode_text, embedded_files, extract_pages,
        form_fields, format_page_label, links, metadata, outline, page, page_count, page_label, page_label_ranges,
        pages, portfolio, remove_annotation, remove_embedded_file, remove_pages, reorder_pages, set_crop_box,
        set_metadata, set_page_order, set_rotation,
    };
}

/// Saving: incremental saves and full rewrites, encrypted or not.
pub mod write {
    pub use crate::internal::core::write::{Encryption, EncryptionAlgorithm, Permissions, SaveMode, SaveOptions, save};
}

// Reading a page's content

/// Text extraction: glyphs to words, lines, blocks and match-box search.
#[cfg(feature = "content")]
pub mod text {
    pub use crate::internal::content::text::{
        PageText, TextBlock, TextDevice, TextLine, TextMatch, TextRotation, TextWord, extract_page_text,
    };
    pub use crate::internal::content::text_flow::{TextFlow, TextHit, TextPosition, TextUnit};
}

/// The [`Device`] trait, what a device receives as a page
/// is interpreted, and [`draw_page`](device::draw_page), which runs a page
/// against one.
#[cfg(feature = "content")]
pub mod device {
    pub use crate::internal::content::interp::{
        BlendMode, ClipPath, Device, DrawImage, FillPath, FillRule, FillShading, Group, LineCap, LineJoin, MaskId,
        MaskKind, MaskStart, Path, PathElement, ShowGlyph, StrokePath, StrokeStyle, TileFill, TileGrid, TileStart,
        draw_page,
    };
}

/// Content stream operators: reading, writing and their operands.
#[cfg(feature = "content")]
pub mod ops {
    pub use crate::internal::content::ops::{
        Curve, DashPattern, FontSelection, GlyphMetrics, InlineImage, MarkedContentProperties, Op, OpReader,
        PatternColor, Point, Rectangle, ShortCurve, SpacedText, TextPiece, Transform, UnknownOp, write_op, write_ops,
    };
}

/// The color a device paints with.
#[cfg(feature = "content")]
pub mod color {
    pub use crate::internal::content::color::Rgba;
}

/// Fonts, as a device receives them with each glyph.
#[cfg(feature = "content")]
pub mod font {
    pub use crate::internal::content::font::{Code, Font, VerticalMetrics};
}

/// Decoded images.
#[cfg(feature = "content")]
pub mod image {
    pub use crate::internal::content::image::RgbaImage;
}

/// Shadings, as a device receives them.
#[cfg(feature = "content")]
pub mod shading {
    pub use crate::internal::content::shading::{
        Axial, ColorStop, MeshVertex, OffsetVertex, Radial, Shading, ShadingGeometry,
    };
}

// Creating content

/// Creating content: new documents built page by page, and fonts
/// embedded cut down to the glyphs used.
#[cfg(feature = "edit")]
pub mod edit {
    pub use crate::internal::edit::{
        AnnotationKind, BuildError, DocumentBuilder, FontEmbedder, FontError, FontId, FormError, FreeText, ImageId,
        NewAnnotation, PageBuilder, ShapedText, Stamp, add_annotation, flatten_form, set_annotation_color,
        set_annotation_contents, set_field_value, update_appearance,
    };
}

// Drawing

/// Drawing pages to pixels.
#[cfg(feature = "render")]
pub mod render {
    pub use crate::internal::render::{
        Bitmap, POINTS_PER_INCH, Placement, Rasterizer, RenderOptions, render_page, render_page_at,
    };
}
