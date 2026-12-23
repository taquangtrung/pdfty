//! The PDF file syntax: objects, tokens, and reading indirect objects.

#[cfg(feature = "content")]
pub mod content;
pub(crate) mod lexer;
mod object;
pub(crate) mod object_stream;
pub(crate) mod parser;
pub(crate) mod reader;
mod repair;
mod xref;

pub use object::{Dictionary, Name, Object, ObjectId, PdfString, Stream, StringFormat};
pub use xref::{CompressedEntry, Xref, XrefEntry};

pub(crate) use repair::rebuild_xref;
pub(crate) use xref::read_xref;
