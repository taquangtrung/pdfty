//! Whether a transparency group's contents blend.
//!
//! A group that is not isolated starts from what lies below it, but that
//! changes what it draws only where its contents use a blend mode other
//! than Normal: drawn with Normal alone, it composites the same either
//! way. Whether they do is read from the graphics states its resources
//! hold, and those of the forms it may draw, without running anything.

use std::collections::HashMap;
#[cfg(feature = "render")]
use std::collections::HashSet;

use crate::internal::core::error::Result;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object, ObjectId};

use super::device::BlendMode;
use super::read_blend;

// ========================================================================
// Data Structures
// ========================================================================

/// Whether each form read so far blends, so that a page drawing a form
/// many times reads its resources once.
#[derive(Debug, Default)]
pub(super) struct BlendScan {
    forms: HashMap<ObjectId, bool>,
}

// ========================================================================
// BlendScan
// ========================================================================

impl BlendScan {
    /// Whether the form `id`, run with `resources`, its own or those it
    /// inherits, blends, reading forms it may draw to `depth` deep.
    pub(super) fn form_blends(
        &mut self,
        store: &Store,
        id: Option<ObjectId>,
        resources: &Dictionary,
        depth: usize,
    ) -> Result<bool> {
        if let Some(blends) = id.and_then(|id| self.forms.get(&id)) {
            return Ok(*blends);
        }
        if let Some(id) = id {
            self.forms.insert(id, false);
        }
        let blends = self.resources_blend(store, resources, depth)?;
        if let Some(id) = id {
            self.forms.insert(id, blends);
        }
        Ok(blends)
    }

    /// Whether `resources` hold a graphics state with a blend mode other
    /// than Normal, or a form whose own resources do, read to `depth`
    /// forms deep.
    fn resources_blend(&mut self, store: &Store, resources: &Dictionary, depth: usize) -> Result<bool> {
        if let Some(states) = store.get_key(resources, b"ExtGState")?
            && let Ok(states) = states.as_dict()
        {
            for (_, state) in states.iter() {
                let state = store.resolve(state)?;
                let Ok(state) = state.as_dict() else { continue };
                if let Some(blend) = store.get_key(state, b"BM")?
                    && read_blend(&blend) != BlendMode::Normal
                {
                    return Ok(true);
                }
            }
        }
        let Some(depth) = depth.checked_sub(1) else { return Ok(false) };
        let Some(xobjects) = store.get_key(resources, b"XObject")? else { return Ok(false) };
        let Ok(xobjects) = xobjects.as_dict() else { return Ok(false) };
        for (_, entry) in xobjects.iter() {
            if let Some(id) = entry.as_reference()
                && self.drawn_form_blends(store, id, depth)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether `id`, which a form's resources name, is a form whose own
    /// resources blend. A form met again while its resources are read
    /// counts as not blending, so a cycle ends; one without resources uses
    /// those already being read.
    fn drawn_form_blends(&mut self, store: &Store, id: ObjectId, depth: usize) -> Result<bool> {
        if let Some(&blends) = self.forms.get(&id) {
            return Ok(blends);
        }
        self.forms.insert(id, false);
        let reference = Object::Reference(id);
        let object = store.resolve(&reference)?;
        let Ok(stream) = object.as_stream() else { return Ok(false) };
        let subtype = store.get_key(&stream.dict, b"Subtype")?;
        if !matches!(subtype.as_deref().and_then(|subtype| subtype.as_name().ok()), Some(b"Form")) {
            return Ok(false);
        }
        let blends = match store.get_key(&stream.dict, b"Resources")? {
            Some(resources) => match resources.as_dict() {
                Ok(resources) => self.resources_blend(store, resources, depth)?,
                Err(_) => false,
            },
            None => false,
        };
        self.forms.insert(id, blends);
        Ok(blends)
    }
}

// ========================================================================
// Overprinting
// ========================================================================

/// Whether `resources`, or a form or pattern they name, read to `depth`
/// deep, hold a graphics state that overprints, whether or not anything
/// sets it, as common viewers decide whether to simulate overprinting.
/// Each object in `seen` is read once.
#[cfg(feature = "render")]
pub(super) fn resources_overprint(
    store: &Store,
    resources: &Dictionary,
    depth: usize,
    seen: &mut HashSet<ObjectId>,
) -> Result<bool> {
    if let Some(states) = store.get_key(resources, b"ExtGState")?
        && let Ok(states) = states.as_dict()
    {
        for (_, state) in states.iter() {
            if state_overprints(store, state)? {
                return Ok(true);
            }
        }
    }
    let Some(depth) = depth.checked_sub(1) else { return Ok(false) };
    for category in [b"XObject".as_slice(), b"Pattern"] {
        let Some(entries) = store.get_key(resources, category)? else { continue };
        let Ok(entries) = entries.as_dict() else { continue };
        for (_, entry) in entries.iter() {
            let Some(id) = entry.as_reference() else { continue };
            if !seen.insert(id) {
                continue;
            }
            let object = store.resolve(entry)?;
            let dict = match (object.as_stream(), object.as_dict()) {
                (Ok(stream), _) => &stream.dict,
                (_, Ok(dict)) => dict,
                (Err(_), Err(_)) => continue,
            };
            // A shading pattern's state.
            if let Some(state) = dict.get(b"ExtGState")
                && state_overprints(store, state)?
            {
                return Ok(true);
            }
            if let Some(inner) = store.get_key(dict, b"Resources")?
                && let Ok(inner) = inner.as_dict()
                && resources_overprint(store, inner, depth, seen)?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether the graphics state `state` overprints its strokes, the flag
/// that turns overprinting on.
#[cfg(feature = "render")]
fn state_overprints(store: &Store, state: &Object) -> Result<bool> {
    let state = store.resolve(state)?;
    let Ok(state) = state.as_dict() else { return Ok(false) };
    Ok(matches!(store.get_key(state, b"OP")?.as_deref(), Some(Object::Boolean(true))))
}
