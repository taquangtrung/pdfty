//! The links of a page: the areas a viewer follows when clicked.

use crate::internal::core::error::Result;
use crate::internal::core::model::destination::{Resolver, Target};
use crate::internal::core::model::typed::FromObject;
use crate::internal::core::model::{Page, Rect};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object};

// ========================================================================
// Data Structures
// ========================================================================

/// An area of a page that leads somewhere.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    /// The area, in default user space.
    pub rect: Rect,
    /// Where it leads, if anywhere.
    pub target: Option<Target>,
}

typed_dictionary! {
    /// An annotation, as far as links need it.
    struct LinkAnnotation {
        action: Option<Dictionary> = b"A",
        destination: Option<Object> = b"Dest",
        rect: Option<Rect> = b"Rect",
        subtype: Option<Name> = b"Subtype",
    }
}

// ========================================================================
// Links
// ========================================================================

/// The link annotations of `page`, in the order of its `/Annots`. One
/// with no `/Rect` is left out, as it covers nothing.
pub fn links(store: &Store, page: &Page) -> Result<Vec<Link>> {
    let Some(annotations) = store.get_key(&page.dict, b"Annots")? else { return Ok(Vec::new()) };
    let Ok(annotations) = annotations.as_array() else { return Ok(Vec::new()) };
    let resolver = Resolver::new(store);
    let mut links = Vec::new();
    for annotation in annotations {
        store.limits().check_cancelled()?;
        let Some(dict) = Dictionary::from_object(store, annotation)? else { continue };
        let annotation = LinkAnnotation::read(store, &dict)?;
        if annotation.subtype.as_ref().map(Name::as_bytes) != Some(b"Link") {
            continue;
        }
        let Some(rect) = annotation.rect else { continue };
        let target = resolver.target(annotation.destination.as_ref(), annotation.action.as_ref())?;
        links.push(Link { rect, target });
    }
    Ok(links)
}
