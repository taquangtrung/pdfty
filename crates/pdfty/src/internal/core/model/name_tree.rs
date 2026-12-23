//! Name trees and number trees (ISO 32000-1, 7.9.6 and 7.9.7): the pairs
//! their leaves hold, in the order the tree holds them.

use std::collections::HashSet;

use crate::internal::core::error::Result;
use crate::internal::core::model::typed::FromObject;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object};

// ========================================================================
// Constants
// ========================================================================

/// The key of a name tree leaf's pairs.
pub(crate) const NAMES: &[u8] = b"Names";
/// The key of a number tree leaf's pairs.
pub(crate) const NUMS: &[u8] = b"Nums";
/// The key of a node's children.
const KIDS: &[u8] = b"Kids";

// ========================================================================
// Reading
// ========================================================================

/// Every key and value pair under `root`, depth first, with `leaf_key`
/// naming the pairs' array: [`NAMES`] or [`NUMS`]. Keys and values are as
/// written, references unresolved. A node reached twice through the same
/// reference is read once, so a tree whose kids loop ends.
pub(crate) fn tree_pairs(store: &Store, root: &Dictionary, leaf_key: &[u8]) -> Result<Vec<[Object; 2]>> {
    let mut pairs = Vec::new();
    let mut pending = vec![Object::Dictionary(root.clone())];
    let mut seen = HashSet::new();
    while let Some(node) = pending.pop() {
        store.limits().check_cancelled()?;
        if node.as_reference().is_some_and(|id| !seen.insert(id)) {
            continue;
        }
        let Some(dict) = Dictionary::from_object(store, &node)? else { continue };
        if let Some(items) = store.get_key(&dict, leaf_key)?
            && let Ok(items) = items.as_array()
        {
            pairs.extend(items.as_chunks::<2>().0.iter().cloned());
        }
        if let Some(kids) = store.get_key(&dict, KIDS)?
            && let Ok(kids) = kids.as_array()
        {
            pending.extend(kids.iter().rev().cloned());
        }
    }
    Ok(pairs)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use crate::internal::core::syntax::Name;

    use super::*;

    fn dict<const N: usize>(entries: [(&[u8], Object); N]) -> Dictionary {
        entries.into_iter().map(|(key, value)| (Name::from(key), value)).collect()
    }

    #[test]
    fn test_tree_pairs_reads_kids_in_order_and_ends_on_a_kid_loop() {
        let mut store = Store::new(Limits::default());
        let first =
            store.insert(Object::Dictionary(dict([(NAMES, Object::Array(vec![Object::Integer(0), Object::Null]))])));
        let looping = store.insert(Object::Null);
        let second = dict([
            (NAMES, Object::Array(vec![Object::Integer(5), Object::Null])),
            (KIDS, Object::Array(vec![Object::Reference(looping), Object::Reference(looping)])),
        ]);
        store.update(looping, Object::Dictionary(second));
        let root = dict([(KIDS, Object::Array(vec![Object::Reference(first), Object::Reference(looping)]))]);

        let keys: Vec<i64> =
            tree_pairs(&store, &root, NAMES).unwrap().iter().map(|[key, _]| key.as_integer().unwrap()).collect();
        assert_eq!(keys, [0, 5]);
    }
}
