//! Caps on everything a file controls.
//!
//! The defaults are safe for untrusted input. A caller that trusts its
//! files can raise them; one that runs many reads at once can lower them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::internal::core::error::{DEFAULT_MAX_WARNINGS, Error, LimitExceeded, LimitKind, Result};

// ========================================================================
// Constants
// ========================================================================

const DEFAULT_MAX_CACHED_FONT_BYTES: u64 = 256 << 20;
const DEFAULT_MAX_CACHED_IMAGE_BYTES: u64 = 256 << 20;
const DEFAULT_MAX_CACHED_OBJECTS: usize = 1 << 18;
const DEFAULT_MAX_CACHED_OBJECT_STREAM_BYTES: u64 = 64 << 20;
const DEFAULT_MAX_CACHED_SHADING_BYTES: u64 = 64 << 20;
const DEFAULT_MAX_DECODED_SIZE: u64 = 256 * 1024 * 1024;
const DEFAULT_MAX_DEPTH: u32 = 256;
const DEFAULT_MAX_FORM_DEPTH: u32 = 64;
const DEFAULT_MAX_FUNCTION_SAMPLES: u64 = 1 << 20;
const DEFAULT_MAX_LAYER_BYTES: u64 = 512 << 20;
const DEFAULT_MAX_MASK_BYTES: u64 = 512 << 20;
const DEFAULT_MAX_OPERATORS: u64 = 50_000_000;
const DEFAULT_MAX_PAGE_DECODED_BYTES: u64 = 2 << 30;
const DEFAULT_MAX_PAGE_PIXELS: u64 = 100_000_000;
const DEFAULT_MAX_SHADING_TRIANGLES: u64 = 1 << 18;
const DEFAULT_MAX_XREF_CHAIN: u32 = 1024;

// ========================================================================
// Data Structures
// ========================================================================

/// The caps one read or page drawing runs under.
///
/// Start from [`Limits::default`] and change the caps that matter, by
/// field or with the `with_` methods; new caps may be added in any release.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Limits {
    /// A flag the caller sets from another thread to stop the read.
    pub cancel: Option<Arc<AtomicBool>>,
    /// The most bytes of fonts a store keeps, by what reading them
    /// decoded, so that every page that uses one reads it once.
    pub max_cached_font_bytes: u64,
    /// The most bytes of decoded images a store keeps, to draw an image
    /// again, or the next tile of its page, without decoding it. A page
    /// being drawn may hold as much again.
    pub max_cached_image_bytes: u64,
    /// The most objects a store keeps loaded from the file; at the cap
    /// they are all forgotten, and read again as needed.
    pub max_cached_objects: usize,
    /// The most decoded bytes of object streams a store keeps, to read
    /// their members without decoding them again.
    pub max_cached_object_stream_bytes: u64,
    /// The most bytes of read shadings a page keeps, to draw one again
    /// without reading it.
    pub max_cached_shading_bytes: u64,
    /// The most bytes decoding one stream may produce.
    pub max_decoded_size: u64,
    /// How deep arrays and dictionaries may nest.
    pub max_depth: u32,
    /// How deep form XObjects may nest inside each other.
    pub max_form_depth: u32,
    /// The most samples one sampled function may hold, its outputs
    /// counted apart; a larger one is not read.
    pub max_function_samples: u64,
    /// The most bytes the layers of a rasterizer's open transparency
    /// groups take together; past it a group blends without a layer.
    pub max_layer_bytes: u64,
    /// The most bytes a rasterizer's finished soft masks take together;
    /// past it a mask is dropped and what it covers drawn unmasked.
    pub max_mask_bytes: u64,
    /// How many content stream operators drawing one page may run, form
    /// XObjects included.
    pub max_operators: u64,
    /// The most bytes drawing one page may decode, its content streams,
    /// images and shadings together.
    pub max_page_decoded_bytes: u64,
    /// The most pixels a page may be drawn with, its width times its
    /// height: every transparency group above it costs as many again.
    pub max_page_pixels: u64,
    /// The most triangles one mesh shading is cut into; the rest of the
    /// mesh is not drawn, and patches are cut coarser to fit.
    pub max_shading_triangles: u64,
    /// The most warnings a read keeps; past it they are counted.
    pub max_warnings: usize,
    /// How many cross-reference sections may be chained.
    pub max_xref_chain: u32,
}

// ========================================================================
// Limits
// ========================================================================

impl Default for Limits {
    fn default() -> Self {
        Self {
            cancel: None,
            max_cached_font_bytes: DEFAULT_MAX_CACHED_FONT_BYTES,
            max_cached_image_bytes: DEFAULT_MAX_CACHED_IMAGE_BYTES,
            max_cached_objects: DEFAULT_MAX_CACHED_OBJECTS,
            max_cached_object_stream_bytes: DEFAULT_MAX_CACHED_OBJECT_STREAM_BYTES,
            max_cached_shading_bytes: DEFAULT_MAX_CACHED_SHADING_BYTES,
            max_decoded_size: DEFAULT_MAX_DECODED_SIZE,
            max_depth: DEFAULT_MAX_DEPTH,
            max_form_depth: DEFAULT_MAX_FORM_DEPTH,
            max_function_samples: DEFAULT_MAX_FUNCTION_SAMPLES,
            max_layer_bytes: DEFAULT_MAX_LAYER_BYTES,
            max_mask_bytes: DEFAULT_MAX_MASK_BYTES,
            max_operators: DEFAULT_MAX_OPERATORS,
            max_page_decoded_bytes: DEFAULT_MAX_PAGE_DECODED_BYTES,
            max_page_pixels: DEFAULT_MAX_PAGE_PIXELS,
            max_shading_triangles: DEFAULT_MAX_SHADING_TRIANGLES,
            max_warnings: DEFAULT_MAX_WARNINGS,
            max_xref_chain: DEFAULT_MAX_XREF_CHAIN,
        }
    }
}

impl Limits {
    setters! {
        /// Sets [`Self::cancel`].
        with_cancel: cancel: Option<Arc<AtomicBool>>;
        /// Sets [`Self::max_cached_font_bytes`].
        with_max_cached_font_bytes: max_cached_font_bytes: u64;
        /// Sets [`Self::max_cached_image_bytes`].
        with_max_cached_image_bytes: max_cached_image_bytes: u64;
        /// Sets [`Self::max_cached_objects`].
        with_max_cached_objects: max_cached_objects: usize;
        /// Sets [`Self::max_cached_object_stream_bytes`].
        with_max_cached_object_stream_bytes: max_cached_object_stream_bytes: u64;
        /// Sets [`Self::max_cached_shading_bytes`].
        with_max_cached_shading_bytes: max_cached_shading_bytes: u64;
        /// Sets [`Self::max_decoded_size`].
        with_max_decoded_size: max_decoded_size: u64;
        /// Sets [`Self::max_depth`].
        with_max_depth: max_depth: u32;
        /// Sets [`Self::max_form_depth`].
        with_max_form_depth: max_form_depth: u32;
        /// Sets [`Self::max_function_samples`].
        with_max_function_samples: max_function_samples: u64;
        /// Sets [`Self::max_layer_bytes`].
        with_max_layer_bytes: max_layer_bytes: u64;
        /// Sets [`Self::max_mask_bytes`].
        with_max_mask_bytes: max_mask_bytes: u64;
        /// Sets [`Self::max_operators`].
        with_max_operators: max_operators: u64;
        /// Sets [`Self::max_page_decoded_bytes`].
        with_max_page_decoded_bytes: max_page_decoded_bytes: u64;
        /// Sets [`Self::max_page_pixels`].
        with_max_page_pixels: max_page_pixels: u64;
        /// Sets [`Self::max_shading_triangles`].
        with_max_shading_triangles: max_shading_triangles: u64;
        /// Sets [`Self::max_warnings`].
        with_max_warnings: max_warnings: usize;
        /// Sets [`Self::max_xref_chain`].
        with_max_xref_chain: max_xref_chain: u32;
    }

    /// Fails with [`Error::Cancelled`] if the caller set the cancel flag.
    pub fn check_cancelled(&self) -> Result<()> {
        match &self.cancel {
            Some(flag) if flag.load(Ordering::Relaxed) => Err(Error::Cancelled),
            Some(_) | None => Ok(()),
        }
    }

    /// Fails if `value` is over `limit` for the cap `kind`.
    pub fn check(kind: LimitKind, value: u64, limit: u64) -> Result<()> {
        if value > limit {
            return Err(Error::Limit(LimitExceeded { kind, limit }));
        }
        Ok(())
    }
}
