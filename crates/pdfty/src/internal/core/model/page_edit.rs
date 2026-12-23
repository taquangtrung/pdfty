//! Page edits: reorder, remove, rotate, crop, and copy pages between
//! documents (merge and split).
//!
//! Reordering flattens the page tree: every page becomes a direct kid of the
//! root `/Pages` node, with the attributes it inherited copied into its own
//! dictionary, so moving it cannot change how it looks.

use std::collections::{HashMap, HashSet};

use crate::internal::core::error::{Error, PageEditError, PageOutOfRange, Result};
use crate::internal::core::model::pages::{DIRECT_PAGE, Page, Rect, pages};
use crate::internal::core::store::{INHERITABLE, Store};
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, Stream};

// ========================================================================
// Constants
// ========================================================================

const RIGHT_ANGLE: u16 = 90;

// ========================================================================
// Reordering
// ========================================================================

/// Makes `order` the document's pages, in that order. Pages of the document
/// left out are removed; a page may appear once.
pub fn set_page_order(store: &mut Store, order: &[ObjectId]) -> Result<()> {
    let mut seen = HashSet::new();
    if let Some(duplicate) = order.iter().find(|id| !seen.insert(id.number)) {
        return Err(Error::PageEdit(PageEditError::DuplicatePage(*duplicate)));
    }
    let current = pages(store)?
        .into_iter()
        .map(|page| Ok((editable(page.id)?.number, page)))
        .collect::<Result<HashMap<u32, Page>>>()?;
    let root = page_tree_root(store)?;
    for id in order {
        let mut dict = match current.get(&id.number) {
            Some(page) => page.dict.clone(),
            None => store.get(*id)?.as_dict().map_err(|_| Error::PageEdit(PageEditError::NotAPage(*id)))?.clone(),
        };
        dict.insert(b"Type", Name::from(b"Page"));
        dict.insert(b"Parent", root);
        store.update(*id, Object::Dictionary(dict));
    }
    let mut root_dict = store.get(root)?.as_dict()?.clone();
    for key in INHERITABLE {
        root_dict.remove(key);
    }
    root_dict.insert(b"Type", Name::from(b"Pages"));
    root_dict.insert(b"Kids", Object::Array(order.iter().copied().map(Object::Reference).collect()));
    root_dict.insert(b"Count", i64::try_from(order.len()).unwrap_or(i64::MAX));
    store.update(root, Object::Dictionary(root_dict));
    Ok(())
}

/// Removes the pages at `indices` (counted from 0).
pub fn remove_pages(store: &mut Store, indices: &[usize]) -> Result<()> {
    let ids = page_ids(store)?;
    check_indices(indices, ids.len())?;
    let removed: HashSet<usize> = indices.iter().copied().collect();
    let kept: Vec<ObjectId> =
        ids.iter().enumerate().filter(|(index, _)| !removed.contains(index)).map(|(_, id)| *id).collect();
    set_page_order(store, &kept)
}

/// Moves the pages so that `new_order[i]` is the index of the page that
/// becomes page `i`. Indices left out are removed.
pub fn reorder_pages(store: &mut Store, new_order: &[usize]) -> Result<()> {
    let ids = page_ids(store)?;
    check_indices(new_order, ids.len())?;
    let order: Vec<ObjectId> = new_order.iter().map(|&index| ids[index]).collect();
    set_page_order(store, &order)
}

// ========================================================================
// One page
// ========================================================================

/// Sets the rotation of the page at `index` to `degrees`, a multiple of 90.
pub fn set_rotation(store: &mut Store, index: usize, degrees: u16) -> Result<()> {
    if !degrees.is_multiple_of(RIGHT_ANGLE) {
        return Err(Error::PageEdit(PageEditError::Rotation(degrees)));
    }
    edit_page(store, index, |dict| dict.insert(b"Rotate", i64::from(degrees % (4 * RIGHT_ANGLE))))
}

/// Sets the crop box of the page at `index`.
pub fn set_crop_box(store: &mut Store, index: usize, crop: Rect) -> Result<()> {
    let numbers = [crop.x0, crop.y0, crop.x1, crop.y1].map(Object::Real);
    edit_page(store, index, |dict| dict.insert(b"CropBox", Object::Array(numbers.to_vec())))
}

fn edit_page(store: &mut Store, index: usize, change: impl FnOnce(&mut Dictionary)) -> Result<()> {
    let id = page_id(store, index)?;
    let mut dict = store.get(id)?.as_dict()?.clone();
    change(&mut dict);
    store.update(id, Object::Dictionary(dict));
    Ok(())
}

// ========================================================================
// Copying between documents
// ========================================================================

/// Copies the pages at `indices` of `source` to the end of `target`, with
/// everything they use, and returns their ids in `target`.
pub fn append_pages(target: &mut Store, source: &Store, indices: &[usize]) -> Result<Vec<ObjectId>> {
    let source_pages = pages(source)?;
    check_indices(indices, source_pages.len())?;
    let mut copier = Copier { map: HashMap::new(), pending: Vec::new(), source };
    let new_ids = indices
        .iter()
        .map(|&index| {
            let page = &source_pages[index];
            let mut dict = page.dict.clone();
            dict.remove(b"Parent");
            copier.copy_object_as(target, editable(page.id)?, &Object::Dictionary(dict))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut order = page_ids(target)?;
    order.extend(&new_ids);
    set_page_order(target, &order)?;
    Ok(new_ids)
}

/// A new document holding the pages at `indices` of `source`.
pub fn extract_pages(source: &Store, indices: &[usize]) -> Result<Store> {
    let mut target = Store::new(source.limits().clone());
    append_pages(&mut target, source, indices)?;
    Ok(target)
}

/// Copies objects from one store into another, each object once.
///
/// A reference reserves its object's number in the target and queues the
/// object, so a long chain of references is copied in a loop, not by a
/// recursion as deep as the chain.
struct Copier<'s> {
    map: HashMap<u32, ObjectId>,
    pending: Vec<PendingCopy>,
    source: &'s Store,
}

/// An object reserved in the target and not yet copied.
struct PendingCopy {
    source: ObjectId,
    target: ObjectId,
}

impl Copier<'_> {
    /// Inserts `object`, standing for `id` in the source, into `target`,
    /// with every object it reaches.
    fn copy_object_as(&mut self, target: &mut Store, id: ObjectId, object: &Object) -> Result<ObjectId> {
        if let Some(&copied) = self.map.get(&id.number) {
            return Ok(copied);
        }
        // Reserve the number first, so references back to this object resolve.
        let new_id = target.insert(Object::Null);
        self.map.insert(id.number, new_id);
        let copied = self.copy_references(target, object)?;
        target.update(new_id, copied);
        self.copy_pending(target)?;
        Ok(new_id)
    }

    /// Copies the queued objects, and those they queue in turn.
    fn copy_pending(&mut self, target: &mut Store) -> Result<()> {
        while let Some(pending) = self.pending.pop() {
            self.source.limits().check_cancelled()?;
            let object = self.source.get(pending.source)?;
            let copied = self.copy_references(target, &object)?;
            target.update(pending.target, copied);
        }
        Ok(())
    }

    /// The id in `target` of the source's object `id`, reserved and queued
    /// for copying if it was not reached before.
    fn reserve(&mut self, target: &mut Store, id: ObjectId) -> ObjectId {
        if let Some(&copied) = self.map.get(&id.number) {
            return copied;
        }
        let new_id = target.insert(Object::Null);
        self.map.insert(id.number, new_id);
        self.pending.push(PendingCopy { source: id, target: new_id });
        new_id
    }

    /// A copy of `object` whose references point at copies in `target`,
    /// reserved here and filled by [`Self::copy_pending`]. A page's
    /// `/Parent` is not followed, so the source's page tree stays behind.
    fn copy_references(&mut self, target: &mut Store, object: &Object) -> Result<Object> {
        Ok(match object {
            Object::Reference(id) => Object::Reference(self.reserve(target, *id)),
            Object::Array(items) => {
                Object::Array(items.iter().map(|item| self.copy_references(target, item)).collect::<Result<_>>()?)
            }
            Object::Dictionary(dict) => Object::Dictionary(self.copy_dict(target, dict)?),
            Object::Stream(stream) => {
                Object::Stream(Stream { data: stream.data.clone(), dict: self.copy_dict(target, &stream.dict)? })
            }
            Object::Boolean(_)
            | Object::Integer(_)
            | Object::Name(_)
            | Object::Null
            | Object::Real(_)
            | Object::String(_) => object.clone(),
        })
    }

    fn copy_dict(&mut self, target: &mut Store, dict: &Dictionary) -> Result<Dictionary> {
        let is_page = dict.has_type(b"Page");
        dict.iter()
            .filter(|(key, _)| !(is_page && key.as_bytes() == b"Parent"))
            .map(|(key, value)| Ok((key.clone(), self.copy_references(target, value)?)))
            .collect()
    }
}

// ========================================================================
// Helpers
// ========================================================================

/// The object of the page at `index`.
pub(crate) fn page_id(store: &Store, index: usize) -> Result<ObjectId> {
    let ids = page_ids(store)?;
    check_indices(&[index], ids.len())?;
    Ok(ids[index])
}

fn page_ids(store: &Store) -> Result<Vec<ObjectId>> {
    pages(store)?.into_iter().map(|page| editable(page.id)).collect()
}

/// `id`, unless it is a page held directly in its parent, which has no
/// object of its own to edit or copy.
fn editable(id: ObjectId) -> Result<ObjectId> {
    if id == DIRECT_PAGE {
        return Err(Error::PageEdit(PageEditError::DirectPage));
    }
    Ok(id)
}

fn page_tree_root(store: &Store) -> Result<ObjectId> {
    let catalog = store.catalog()?;
    catalog.as_dict()?.get(b"Pages").and_then(Object::as_reference).ok_or(Error::PageEdit(PageEditError::NoPageTree))
}

fn check_indices(indices: &[usize], count: usize) -> Result<()> {
    match indices.iter().find(|&&index| index >= count) {
        Some(index) => Err(Error::PageEdit(PageEditError::NoSuchPage(PageOutOfRange { count, index: *index }))),
        None => Ok(()),
    }
}
