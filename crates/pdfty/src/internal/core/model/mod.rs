//! Typed views over the untyped objects: the parts programs work with.

#[macro_use]
mod typed;

mod annotations;
mod catalog;
mod destination;
mod embedded_files;
mod forms;
mod links;
mod metadata;
mod missing_font;
mod name_tree;
mod outline;
mod page_edit;
mod page_labels;
mod pages;

pub use annotations::{Annotation, annotations, remove_annotation};
pub use destination::{Destination, Target, View, Xyz};
pub use embedded_files::{
    EmbeddedFile, Portfolio, PortfolioView, add_embedded_file, embedded_files, portfolio, remove_embedded_file,
};
#[cfg(feature = "edit")]
pub(crate) use forms::{FLAG_COMB, FLAG_MULTILINE, FLAG_PASSWORD, OFF, acro_form, choice_options, on_states};
pub use forms::{FieldKind, FormField, form_fields};
pub use links::{Link, links};
pub use metadata::{Metadata, metadata, set_metadata};
pub use missing_font::{FontSource, MissingFont, StandardFont};
pub use outline::{OutlineItem, outline};

#[cfg(feature = "edit")]
pub(crate) use page_edit::page_id;
pub use page_edit::{
    append_pages, extract_pages, remove_pages, reorder_pages, set_crop_box, set_page_order, set_rotation,
};
pub use page_labels::{LabelStyle, PageLabelRange, format_page_label, page_label, page_label_ranges};
pub use pages::{DIRECT_PAGE, Page, Rect, page, page_count, pages};
pub use typed::decode_text;
#[cfg(feature = "edit")]
pub(crate) use typed::{FromObject, read_entry};
pub(crate) use typed::{encode_pdf_doc, encode_text};
