//! The PDF file layer of pdfty.
//!
//! This layer reads and writes the file itself: the syntax, cross-reference
//! data and repair, the object store, the writer, and the typed model.

/// Writes a chainable setter for each listed field of an options type.
macro_rules! setters {
    ($($(#[$doc:meta])* $name:ident: $field:ident: $ty:ty;)*) => {
        $(
            $(#[$doc])*
            #[must_use]
            pub fn $name(mut self, value: $ty) -> Self {
                self.$field = value;
                self
            }
        )*
    };
}

// Errors and limits
pub mod error;
pub mod limits;

// Reading
pub mod crypt;
pub mod filter;
pub mod source;
pub mod store;
pub mod syntax;

// Writing
pub mod write;

// Typed model
pub mod model;
