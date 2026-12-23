//! Optional content: which layers a viewer shows by default.
//!
//! The catalog's `/OCProperties /D` sets each optional content group on
//! or off. Content marked `/OC`, and forms, images and annotations with an
//! `/OC` entry, are drawn only while what they name is visible: a group,
//! or a membership dictionary that combines groups by `/P` or `/VE`. A
//! group's own `/Usage /View /ViewState` outranks `/D`, as in MuPDF.

use std::collections::HashSet;

use crate::internal::core::error::Result;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object, ObjectId};

// ========================================================================
// Constants
// ========================================================================

/// How deep a `/VE` visibility expression may nest before it counts as
/// visible, so a hostile cycle ends.
const MAX_EXPRESSION_DEPTH: usize = 32;

// ========================================================================
// Data Structures
// ========================================================================

/// The groups the default configuration turns off.
#[derive(Debug, Default)]
pub(super) struct OptionalContent {
    off: HashSet<ObjectId>,
}

/// How a membership dictionary's `/P` combines its groups.
#[derive(Clone, Copy, Debug)]
enum Policy {
    AllOff,
    AllOn,
    AnyOff,
    AnyOn,
}

// ========================================================================
// OptionalContent
// ========================================================================

impl OptionalContent {
    /// Reads the default configuration from the catalog. A file without
    /// one shows everything.
    pub(super) fn read(store: &Store) -> Result<Self> {
        let catalog = store.catalog()?;
        let Some(properties) = store.get_key(catalog.as_dict()?, b"OCProperties")? else { return Ok(Self::default()) };
        let Ok(properties) = properties.as_dict() else { return Ok(Self::default()) };
        let Some(config) = store.get_key(properties, b"D")? else { return Ok(Self::default()) };
        let Ok(config) = config.as_dict() else { return Ok(Self::default()) };
        let groups = |key: &[u8]| -> Result<Vec<ObjectId>> {
            let Some(list) = store.get_key(config, key)? else { return Ok(Vec::new()) };
            Ok(list.as_array().unwrap_or_default().iter().filter_map(Object::as_reference).collect())
        };
        let base_off = store
            .get_key(config, b"BaseState")?
            .is_some_and(|state| state.as_name().is_ok_and(|state| state == b"OFF"));
        let all = store.get_key(properties, b"OCGs")?;
        let all: Vec<ObjectId> = all
            .as_deref()
            .map(|all| all.as_array().unwrap_or_default().iter().filter_map(Object::as_reference).collect())
            .unwrap_or_default();
        let mut off: HashSet<ObjectId> = groups(b"OFF")?.into_iter().collect();
        if base_off {
            // Every group starts off; `/ON` turns some back on.
            off.extend(all.iter().copied());
        }
        for on in groups(b"ON")? {
            off.remove(&on);
        }
        // A group's own view state outranks the configuration, as in MuPDF.
        for id in all {
            match view_state(store, id)? {
                Some(true) => off.remove(&id),
                Some(false) => off.insert(id),
                None => continue,
            };
        }
        Ok(Self { off })
    }

    /// Whether everything is shown, so no marked content need be checked.
    pub(super) fn is_all_on(&self) -> bool {
        self.off.is_empty()
    }

    /// Whether content tagged with `entry`, a group or a membership
    /// dictionary as written, is visible.
    pub(super) fn is_visible(&self, store: &Store, entry: &Object) -> Result<bool> {
        if self.is_all_on() {
            return Ok(true);
        }
        let id = entry.as_reference();
        let object = store.resolve(entry)?;
        let Ok(dict) = object.as_dict() else { return Ok(true) };
        let kind = store.get_key(dict, b"Type")?;
        if kind.as_deref().is_some_and(|kind| kind.as_name().is_ok_and(|kind| kind == b"OCMD")) {
            return self.is_membership_visible(store, dict);
        }
        Ok(id.is_none_or(|id| !self.off.contains(&id)))
    }

    /// A membership dictionary: its `/VE` expression if it has one, else
    /// its `/OCs` combined by `/P`.
    fn is_membership_visible(&self, store: &Store, dict: &Dictionary) -> Result<bool> {
        if let Some(expression) = dict.get(b"VE") {
            return self.is_expression_visible(store, expression, 0);
        }
        // Some writers name the groups `/OCGs`, as the properties do.
        let groups: Vec<ObjectId> = match dict.get(b"OCs").or_else(|| dict.get(b"OCGs")) {
            Some(Object::Reference(id)) => vec![*id],
            Some(other) => {
                store.resolve(other)?.as_array().unwrap_or_default().iter().filter_map(Object::as_reference).collect()
            }
            None => return Ok(true),
        };
        if groups.is_empty() {
            return Ok(true);
        }
        let policy = match store.get_key(dict, b"P")?.as_deref().and_then(|policy| policy.as_name().ok()) {
            Some(b"AllOn") => Policy::AllOn,
            Some(b"AnyOff") => Policy::AnyOff,
            Some(b"AllOff") => Policy::AllOff,
            Some(_) | None => Policy::AnyOn,
        };
        let is_on = |id: &ObjectId| !self.off.contains(id);
        Ok(match policy {
            Policy::AllOff => !groups.iter().any(is_on),
            Policy::AllOn => groups.iter().all(is_on),
            Policy::AnyOff => !groups.iter().all(is_on),
            Policy::AnyOn => groups.iter().any(is_on),
        })
    }

    /// A visibility expression: a group, or an array of `/And`, `/Or` or
    /// `/Not` and its operands.
    fn is_expression_visible(&self, store: &Store, expression: &Object, depth: usize) -> Result<bool> {
        if depth > MAX_EXPRESSION_DEPTH {
            return Ok(true);
        }
        if let Some(id) = expression.as_reference() {
            let object = store.resolve(expression)?;
            if object.as_array().is_err() {
                return Ok(!self.off.contains(&id));
            }
        }
        let object = store.resolve(expression)?;
        let Ok(items) = object.as_array() else { return Ok(true) };
        let Some((operator, operands)) = items.split_first() else { return Ok(true) };
        let mut values = Vec::with_capacity(operands.len());
        for operand in operands {
            values.push(self.is_expression_visible(store, operand, depth + 1)?);
        }
        Ok(match operator.as_name().ok() {
            Some(b"And") => values.iter().all(|&value| value),
            Some(b"Not") => !values.first().copied().unwrap_or(false),
            Some(b"Or") => values.iter().any(|&value| value),
            Some(_) | None => true,
        })
    }
}

// ========================================================================
// Usage
// ========================================================================

/// Whether group `id`'s `/Usage /View /ViewState` shows it, if it says.
fn view_state(store: &Store, id: ObjectId) -> Result<Option<bool>> {
    let reference = Object::Reference(id);
    let group = store.resolve(&reference)?;
    let Ok(group) = group.as_dict() else { return Ok(None) };
    let Some(usage) = store.get_key(group, b"Usage")? else { return Ok(None) };
    let Ok(usage) = usage.as_dict() else { return Ok(None) };
    let Some(view) = store.get_key(usage, b"View")? else { return Ok(None) };
    let Ok(view) = view.as_dict() else { return Ok(None) };
    let state = store.get_key(view, b"ViewState")?;
    Ok(match state.as_deref().and_then(|state| state.as_name().ok()) {
        Some(b"ON") => Some(true),
        Some(b"OFF") => Some(false),
        Some(_) | None => None,
    })
}
