//! Images kept in the document once decoded, so that a page drawn a tile
//! at a time, or again, decodes and shrinks each of its images once.

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::{Arc, Mutex, PoisonError};

use crate::internal::content::color::Plane;
use crate::internal::content::image::RgbaImage;
use crate::internal::core::syntax::ObjectId;

// ========================================================================
// Data Structures
// ========================================================================

/// The images the pages of one document decoded, within a byte budget.
#[derive(Debug, Default)]
pub(super) struct ImageCache {
    kept: Mutex<KeptImages>,
}

#[derive(Debug, Default)]
struct KeptImages {
    /// What the images and their entries weigh together.
    bytes: u64,
    /// By page too, whose resources may give a color space or a spot ink
    /// another meaning.
    images: HashMap<(ObjectId, ImageKey), Arc<RgbaImage>>,
}

/// What a decoded image depends on besides its page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ImageKey {
    /// The fill color, which a stencil mask paints, as bits.
    pub fill: [u32; 3],
    pub id: ObjectId,
    /// The plane it was decoded for.
    pub plane: Option<Plane>,
    /// The pixels it was decoded for.
    pub shown: [u32; 2],
}

// ========================================================================
// ImageCache
// ========================================================================

impl ImageCache {
    pub fn get(&self, page: ObjectId, key: ImageKey) -> Option<Arc<RgbaImage>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner).images.get(&(page, key)).cloned()
    }

    /// Keeps `image` if it fits `budget` alone, forgetting the others if
    /// it does not fit beside them.
    pub fn insert(&self, page: ObjectId, key: ImageKey, image: &Arc<RgbaImage>, budget: u64) {
        let bytes = weigh(image);
        if bytes > budget {
            return;
        }
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        // Another thread may have decoded the same image meanwhile.
        if kept.images.contains_key(&(page, key)) {
            return;
        }
        if kept.bytes.saturating_add(bytes) > budget {
            *kept = KeptImages::default();
        }
        kept.bytes += bytes;
        kept.images.insert((page, key), Arc::clone(image));
    }
}

/// The bytes keeping `image` takes, its entry included, or a file of tiny
/// images would keep them without end.
fn weigh(image: &RgbaImage) -> u64 {
    (image.data.len() + size_of::<((ObjectId, ImageKey), RgbaImage)>()) as u64
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_kept_images_stay_within_the_budget() {
        let cache = ImageCache::default();
        let page = ObjectId::new(1, 0);
        let key = |number| ImageKey { fill: [0; 3], id: ObjectId::new(number, 0), plane: None, shown: [1, 1] };
        let image = |len| {
            Arc::new(RgbaImage {
                data: vec![0; len],
                has_alpha: false,
                height: 1,
                interpolate: false,
                mask_alpha: false,
                width: 1,
            })
        };
        let budget = 2 * weigh(&image(4));
        let kept = || [2, 3, 4].map(|number| cache.get(page, key(number)).is_some());
        for number in [2, 3, 3] {
            cache.insert(page, key(number), &image(4), budget);
        }
        assert_eq!(kept(), [true, true, false]);
        // One too large to keep leaves the others kept.
        cache.insert(page, key(4), &image(1000), budget);
        assert_eq!(kept(), [true, true, false]);
        cache.insert(page, key(4), &image(4), budget);
        assert_eq!(kept(), [false, false, true]);
    }
}
