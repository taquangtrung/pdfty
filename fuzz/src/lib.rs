//! What the fuzz targets share: a page built from the input, so that every
//! parser above the object model reads bytes the fuzzer chose.
//!
//! - `device`: a device that takes glyphs and draws nothing
//! - `font`: the page's font
//! - `ops`: the operators' round trip
//! - `page`: the page and its other resources
//! - `parts`: how an input is split into the page's parts
//! - `seeds`: the seeds built from that split

mod device;
mod font;
mod ops;
mod page;
mod parts;
pub mod seeds;

pub use device::GlyphDevice;
pub use ops::{is_same_op, read_ops};
pub use page::{draw, limits, page, rasterize, rasterize_page};
pub use parts::Parts;
