//! The document outline: the bookmarks a viewer lists beside the pages.

use std::collections::HashSet;

use crate::internal::core::error::Result;
use crate::internal::core::model::destination::{Resolver, Target};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object, ObjectId};

// ========================================================================
// Data Structures
// ========================================================================

/// One bookmark, with those nested under it.
#[derive(Clone, Debug, PartialEq)]
pub struct OutlineItem {
    /// The bookmarks under this one, in order.
    pub children: Vec<OutlineItem>,
    /// Whether the viewer shows the children at first.
    pub open: bool,
    /// Where the bookmark leads, if anywhere.
    pub target: Option<Target>,
    /// The text shown.
    pub title: String,
}

typed_dictionary! {
    /// The catalog's outline root.
    struct CatalogOutline {
        outlines: Option<Dictionary> = b"Outlines",
    }
}

typed_dictionary! {
    /// The outline root, or one of its items.
    struct OutlineEntry {
        action: Option<Dictionary> = b"A",
        /// Positive when the item is open.
        count: Option<i64> = b"Count",
        destination: Option<Object> = b"Dest",
        first: Option<ObjectId> = b"First",
        next: Option<ObjectId> = b"Next",
        title: Option<String> = b"Title",
    }
}

// ========================================================================
// Outline
// ========================================================================

/// The document's bookmarks, top level first, each with its children.
///
/// An item met twice, through a loop of `/Next` or `/First`, ends the list
/// it is met in; items nested deeper than `max_depth` are left out.
pub fn outline(store: &Store) -> Result<Vec<OutlineItem>> {
    let catalog = store.catalog()?;
    let Some(root) = CatalogOutline::read(store, catalog.as_dict()?)?.outlines else { return Ok(Vec::new()) };
    let first = OutlineEntry::read(store, &root)?.first;
    let resolver = Resolver::new(store);
    let mut seen = HashSet::new();
    read_items(store, &resolver, first, &mut seen, 0)
}

/// The items of one level, from `first` along `/Next`.
fn read_items(
    store: &Store,
    resolver: &Resolver<'_>,
    first: Option<ObjectId>,
    seen: &mut HashSet<ObjectId>,
    depth: u32,
) -> Result<Vec<OutlineItem>> {
    let mut items = Vec::new();
    let mut next = first;
    while let Some(id) = next.filter(|&id| seen.insert(id)) {
        store.limits().check_cancelled()?;
        let object = store.get(id)?;
        let Ok(dict) = object.as_dict() else { break };
        let entry = OutlineEntry::read(store, dict)?;
        let children = if depth < store.limits().max_depth {
            read_items(store, resolver, entry.first, seen, depth + 1)?
        } else {
            Vec::new()
        };
        items.push(OutlineItem {
            children,
            open: entry.count.is_some_and(|count| count > 0),
            target: resolver.target(entry.destination.as_ref(), entry.action.as_ref())?,
            title: entry.title.unwrap_or_default(),
        });
        next = entry.next;
    }
    Ok(items)
}
