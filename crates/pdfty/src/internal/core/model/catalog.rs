//! Editing the catalog, the root of the document's objects.

use crate::internal::core::error::{Error, Result, XrefError};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object, ObjectId};

// ========================================================================
// Editing
// ========================================================================

/// The id of the catalog, from the trailer's `/Root`.
pub(crate) fn catalog_id(store: &Store) -> Result<ObjectId> {
    store.trailer().get(b"Root").and_then(Object::as_reference).ok_or(Error::Xref(XrefError::NoRoot))
}

/// Applies `change` to the catalog and stores the result.
pub(crate) fn edit_catalog<T>(
    store: &mut Store,
    change: impl FnOnce(&mut Store, &mut Dictionary) -> Result<T>,
) -> Result<T> {
    let id = catalog_id(store)?;
    let mut catalog = store.get(id)?.as_dict()?.clone();
    let changed = change(store, &mut catalog)?;
    store.update(id, Object::Dictionary(catalog));
    Ok(changed)
}

/// The dictionary at `key` of `dict`, resolved, with the id it is stored
/// at when it is indirect; an empty one if absent or not a dictionary.
pub(crate) fn sub_dictionary(store: &Store, dict: &Dictionary, key: &[u8]) -> Result<(Dictionary, Option<ObjectId>)> {
    let Some(entry) = dict.get(key) else { return Ok((Dictionary::new(), None)) };
    let id = entry.as_reference();
    let sub = store.resolve(entry)?.as_dict().cloned().unwrap_or_default();
    Ok((sub, id))
}

/// Stores `sub` at `key` of `dict`: in its own object when it was
/// indirect, else in place; an empty `sub` removes the entry.
pub(crate) fn put_sub_dictionary(
    store: &mut Store,
    dict: &mut Dictionary,
    key: &[u8],
    sub: Dictionary,
    id: Option<ObjectId>,
) {
    if sub.is_empty() {
        dict.remove(key);
    } else if let Some(id) = id {
        store.update(id, Object::Dictionary(sub));
    } else {
        dict.insert(key, Object::Dictionary(sub));
    }
}
