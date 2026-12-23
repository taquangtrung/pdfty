//! The implementation, by layer; the crate root re-exports its stable parts.
//!
//! [`core`] is the file layer, [`content`] what a page draws, [`edit`] the
//! editing layer, and [`render`] the rasterizer. Nothing here is public: an
//! item the crate root does not re-export may change in any release.

#[cfg(feature = "content")]
pub mod content;
pub mod core;
#[cfg(feature = "edit")]
pub mod edit;
#[cfg(feature = "render")]
pub mod render;
