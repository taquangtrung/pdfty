//! Page tree counts for a full rewrite.
//!
//! A damaged or carelessly written file can have page tree nodes whose
//! `/Count` disagrees with the pages they hold, or whose `/Kids` point at
//! objects that are gone. Readers that trust `/Count` then report pages that
//! do not exist, so a full rewrite writes each node with the kids that are
//! pages or page tree nodes and the count of the pages actually under it.
//! A kid that refers to a null or missing object is read as an empty page,
//! so the pages after it keep their numbers; it is written as one, held
//! directly in `/Kids`, so the rewritten file reads the same.

use std::collections::{HashMap, HashSet};

use crate::internal::core::error::Result;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId};

// ========================================================================
// Data Structures
// ========================================================================

/// The corrected page tree nodes, by object number, and the nodes seen.
#[derive(Default)]
struct Walk {
    fixed: HashMap<u32, Object>,
    visited: HashSet<u32>,
}

/// The pages under one node's dictionary, and the dictionary corrected if
/// its `/Kids` or `/Count` were wrong.
struct Counted {
    corrected: Option<Dictionary>,
    pages: i64,
}

// ========================================================================
// Page Tree
// ========================================================================

/// Page tree nodes whose `/Kids` or `/Count` need correcting, by object
/// number, with their corrected dictionaries.
pub(crate) fn page_tree_fixes(store: &Store) -> Result<HashMap<u32, Object>> {
    let catalog = store.catalog()?;
    let Some(root) = catalog.as_dict().ok().and_then(|dict| dict.get(b"Pages")).and_then(Object::as_reference) else {
        return Ok(HashMap::new());
    };
    let mut walk = Walk::default();
    walk.count_node(store, root, 0)?;
    Ok(walk.fixed)
}

impl Walk {
    /// The number of pages under the page tree node `id`, or `None` if `id`
    /// is neither a page nor a node, or was already reached by another path.
    fn count_node(&mut self, store: &Store, id: ObjectId, depth: u32) -> Result<Option<i64>> {
        if depth > store.limits().max_depth || !self.visited.insert(id.number) {
            return Ok(None);
        }
        let object = store.get(id)?;
        let Ok(dict) = object.as_dict() else { return Ok(None) };
        let counted = self.count_dict(store, dict, depth)?;
        if let Some(corrected) = counted.corrected {
            self.fixed.insert(id.number, Object::Dictionary(corrected));
        }
        Ok(Some(counted.pages))
    }

    /// Whether `id` is a null or missing object not reached before, which
    /// the reader shows as an empty page; it is marked as reached.
    fn is_null_kid(&mut self, store: &Store, id: ObjectId) -> Result<bool> {
        if self.visited.contains(&id.number) || !matches!(*store.get(id)?, Object::Null) {
            return Ok(false);
        }
        self.visited.insert(id.number);
        Ok(true)
    }

    /// The pages under the page or node `dict`, whether it is an object of
    /// its own or held directly in its parent's `/Kids`, as readers accept.
    fn count_dict(&mut self, store: &Store, dict: &Dictionary, depth: u32) -> Result<Counted> {
        let kids = match store.get_key(dict, b"Kids")? {
            Some(kids) if !dict.has_type(b"Page") => kids,
            Some(_) | None => return Ok(Counted { corrected: None, pages: 1 }),
        };
        let Ok(kids) = kids.as_array() else { return Ok(Counted { corrected: None, pages: 0 }) };
        let mut kept = Vec::with_capacity(kids.len());
        let mut count = 0;
        let mut kid_corrected = false;
        for kid in kids {
            match kid {
                Object::Reference(kid_id) if self.is_null_kid(store, *kid_id)? => {
                    kept.push(Object::Dictionary(Dictionary::from_iter([(
                        Name::from(b"Type"),
                        Object::Name(Name::from(b"Page")),
                    )])));
                    kid_corrected = true;
                    count += 1;
                }
                Object::Reference(kid_id) => {
                    if let Some(pages) = self.count_node(store, *kid_id, depth + 1)? {
                        kept.push(kid.clone());
                        count += pages;
                    }
                }
                Object::Dictionary(kid_dict) if depth < store.limits().max_depth => {
                    let counted = self.count_dict(store, kid_dict, depth + 1)?;
                    kid_corrected |= counted.corrected.is_some();
                    kept.push(Object::Dictionary(counted.corrected.unwrap_or_else(|| kid_dict.clone())));
                    count += counted.pages;
                }
                Object::Array(_)
                | Object::Boolean(_)
                | Object::Dictionary(_)
                | Object::Integer(_)
                | Object::Name(_)
                | Object::Null
                | Object::Real(_)
                | Object::Stream(_)
                | Object::String(_) => {}
            }
        }
        let stated = store.get_key(dict, b"Count")?.and_then(|stated| stated.as_integer().ok());
        if !kid_corrected && kept.len() == kids.len() && stated == Some(count) {
            return Ok(Counted { corrected: None, pages: count });
        }
        let mut corrected: Dictionary = dict.clone();
        corrected.insert(b"Kids", Object::Array(kept));
        corrected.insert(b"Count", Object::Integer(count));
        Ok(Counted { corrected: Some(corrected), pages: count })
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::internal::core::store::OpenOptions;

    fn open(data: &'static [u8]) -> Store {
        Store::open(Bytes::from_static(data), OpenOptions::default()).unwrap()
    }

    const TREE_WITH_MISSING_KID: &[u8] = b"%PDF-1.4\n\
1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n\
2 0 obj <</Type /Pages /Kids [3 0 R 9 0 R 4 0 R] /Count 7>> endobj\n\
3 0 obj <</Type /Page /Parent 2 0 R>> endobj\n\
4 0 obj <</Type /Pages /Parent 2 0 R /Kids [5 0 R] /Count 1>> endobj\n\
5 0 obj <</Type /Page /Parent 4 0 R>> endobj\n\
trailer <</Root 1 0 R>>\n";

    #[test]
    fn test_missing_kid_becomes_an_empty_page_and_count_recomputed() {
        let store = open(TREE_WITH_MISSING_KID);
        let fixes = page_tree_fixes(&store).unwrap();
        assert_eq!(fixes.len(), 1);
        let root = fixes[&2].as_dict().unwrap();
        assert_eq!(root.get(b"Count"), Some(&Object::Integer(3)));
        let kids = root.get(b"Kids").unwrap().as_array().unwrap();
        assert_eq!(kids.len(), 3);
        assert!(kids[1].as_dict().unwrap().has_type(b"Page"));
    }

    #[test]
    fn test_correct_tree_needs_no_fixes() {
        let store = open(
            b"%PDF-1.4\n1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n\
2 0 obj <</Type /Pages /Kids [3 0 R] /Count 1>> endobj\n\
3 0 obj <</Type /Page /Parent 2 0 R>> endobj\ntrailer <</Root 1 0 R>>\n",
        );
        assert!(page_tree_fixes(&store).unwrap().is_empty());
    }

    #[test]
    fn test_page_held_directly_in_kids_is_kept_and_counted() {
        let store = open(
            b"%PDF-1.4\n1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n\
2 0 obj <</Type /Pages /Kids [<</Type /Page>> 3 0 R] /Count 1>> endobj\n\
3 0 obj <</Type /Page /Parent 2 0 R>> endobj\ntrailer <</Root 1 0 R>>\n",
        );
        let root = page_tree_fixes(&store).unwrap().remove(&2).unwrap();
        let root = root.as_dict().unwrap();
        assert_eq!(root.get(b"Count"), Some(&Object::Integer(2)));
        assert_eq!(root.get(b"Kids").unwrap().as_array().unwrap().len(), 2);
    }

    #[test]
    fn test_cycle_is_not_counted_twice() {
        let store = open(
            b"%PDF-1.4\n1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n\
2 0 obj <</Type /Pages /Kids [3 0 R 2 0 R] /Count 1>> endobj\n\
3 0 obj <</Type /Page /Parent 2 0 R>> endobj\ntrailer <</Root 1 0 R>>\n",
        );
        let root = page_tree_fixes(&store).unwrap().remove(&2).unwrap();
        assert_eq!(root.as_dict().unwrap().get(b"Count"), Some(&Object::Integer(1)));
    }
}
