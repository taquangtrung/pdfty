//! The page tree, flattened into pages with their inherited attributes.

use std::collections::HashSet;
use std::sync::Arc;

use crate::internal::core::error::{Result, Warning};
use crate::internal::core::model::typed::read_entry;
use crate::internal::core::store::{INHERITABLE, Store};
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId};

// ========================================================================
// Constants
// ========================================================================

/// US Letter, the size used when a page and its ancestors have no `/MediaBox`.
const DEFAULT_MEDIA_BOX: Rect = Rect { x0: 0.0, x1: 612.0, y0: 0.0, y1: 792.0 };
/// The box a page too small to see is shown as: one point square.
const UNIT_BOX: Rect = Rect { x0: 0.0, x1: 1.0, y0: 0.0, y1: 1.0 };
/// The smallest side, in points, a page is shown with.
const MIN_VIEW_SIDE: f64 = 1.0;
const RIGHT_ANGLE: i64 = 90;

/// The id of a page held directly in its parent's `/Kids`: object 0,
/// which no object has, so it is told apart from any real object.
pub const DIRECT_PAGE: ObjectId = ObjectId::new(0, 0);
const FULL_TURN: i64 = 360;

// ========================================================================
// Data Structures
// ========================================================================

/// One page, with inherited attributes copied into its dictionary.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    /// The page dictionary, with every inheritable attribute it lacked
    /// taken from its nearest ancestor that has it.
    pub dict: Dictionary,
    /// The page object's id.
    pub id: ObjectId,
}

/// A rectangle in default user space, normalized so `x0 <= x1` and `y0 <= y1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// The left edge.
    pub x0: f64,
    /// The right edge.
    pub x1: f64,
    /// The bottom edge.
    pub y0: f64,
    /// The top edge.
    pub y1: f64,
}

/// A node waiting to be visited, with the attributes it inherits.
struct PendingNode {
    /// The node itself when its parent holds it directly, not by reference.
    direct: Option<Dictionary>,
    id: ObjectId,
    /// Shared by the kids of one node, so it is built once per node.
    inherited: Arc<Dictionary>,
}

// ========================================================================
// Page tree
// ========================================================================

/// The document's pages in order.
///
/// A node visited twice (a cycle, or a page listed in two places) is
/// skipped the second time, and a kid that is not a dictionary is skipped,
/// except one that is null: it stands as an empty page, so the
/// pages after it keep the numbers common viewers give them.
/// A kid held directly in its parent's `/Kids`, not by reference, has the
/// id [`DIRECT_PAGE`].
pub fn pages(store: &Store) -> Result<Vec<Page>> {
    let catalog = store.catalog()?;
    let Some(root) = catalog.as_dict()?.get(b"Pages").and_then(Object::as_reference) else {
        return Ok(Vec::new());
    };
    let mut pages = Vec::new();
    let mut visited = HashSet::new();
    let mut stack = vec![PendingNode { direct: None, id: root, inherited: Arc::default() }];
    while let Some(PendingNode { direct, id, inherited }) = stack.pop() {
        store.limits().check_cancelled()?;
        let node = match direct {
            Some(dict) => Arc::new(Object::Dictionary(dict)),
            None if visited.insert(id.number) => store.get(id)?,
            None => continue,
        };
        if matches!(node.as_ref(), Object::Null) {
            store.report(Warning::NullPage(id))?;
            pages.push(Page { dict: with_inherited(store, &Dictionary::new(), &inherited)?, id });
            continue;
        }
        let Ok(dict) = node.as_dict() else { continue };
        let kids = match store.get_key(dict, b"Kids")? {
            Some(kids) if !dict.has_type(b"Page") => kids.as_array().map(<[Object]>::to_vec).unwrap_or_default(),
            Some(_) | None => {
                pages.push(Page { dict: with_inherited(store, dict, &inherited)?, id });
                continue;
            }
        };
        let inherited = Arc::new(with_inherited(store, &inheritable_of(dict), &inherited)?);
        // Pushed in reverse so the first kid is visited first.
        for kid in kids.iter().rev() {
            let (direct, id) = match kid {
                Object::Reference(id) => (None, *id),
                Object::Dictionary(dict) => (Some(dict.clone()), DIRECT_PAGE),
                Object::Array(_)
                | Object::Boolean(_)
                | Object::Integer(_)
                | Object::Name(_)
                | Object::Null
                | Object::Real(_)
                | Object::Stream(_)
                | Object::String(_) => continue,
            };
            stack.push(PendingNode { direct, id, inherited: Arc::clone(&inherited) });
        }
    }
    Ok(pages)
}

/// The number of pages.
///
/// Reads the root node's `/Count`, as readers do, after checking it against
/// the pages and counts of the root's kids, so only the root's kids are
/// loaded. A file whose counts disagree, whose root lists a kid twice, or
/// whose cross-reference data was rebuilt, is walked in full instead, as
/// [`pages`] does. A wrong count deeper in the tree is not caught.
pub fn page_count(store: &Store) -> Result<usize> {
    if !store.is_repaired()
        && let Some(count) = checked_root_count(store)?
    {
        return Ok(count);
    }
    Ok(pages(store)?.len())
}

/// The root's `/Count` if it equals the sum over its kids.
fn checked_root_count(store: &Store) -> Result<Option<usize>> {
    let catalog = store.catalog()?;
    let Some(root) = catalog.as_dict()?.get(b"Pages").and_then(Object::as_reference) else { return Ok(Some(0)) };
    let root = store.get(root)?;
    let Ok(root) = root.as_dict() else { return Ok(None) };
    let Some(stated) = node_count(store, root)? else { return Ok(None) };
    let Some(kids) = store.get_key(root, b"Kids")? else { return Ok(None) };
    let Ok(kids) = kids.as_array() else { return Ok(None) };
    let mut sum = 0_usize;
    let mut seen = HashSet::with_capacity(kids.len());
    for kid in kids {
        store.limits().check_cancelled()?;
        let Some(kid) = kid.as_reference() else { return Ok(None) };
        if !seen.insert(kid.number) {
            return Ok(None);
        }
        let kid = store.get(kid)?;
        let Ok(kid) = kid.as_dict() else { return Ok(None) };
        let size = if kid.has_type(b"Page") || kid.get(b"Kids").is_none() { Some(1) } else { node_count(store, kid)? };
        let Some(size) = size else { return Ok(None) };
        sum = sum.saturating_add(size);
    }
    Ok((sum == stated).then_some(stated))
}

/// A page tree node's `/Count`, if it is a non-negative integer.
fn node_count(store: &Store, dict: &Dictionary) -> Result<Option<usize>> {
    let count = store.get_key(dict, b"Count")?.and_then(|count| count.as_integer().ok());
    Ok(count.and_then(|count| usize::try_from(count).ok()))
}

/// The page at `index`, found by descending the tree with each node's
/// `/Count`, so only the nodes on the way and their direct kids are loaded.
/// A tree whose counts are wrong is walked in full instead.
pub fn page(store: &Store, index: usize) -> Result<Option<Page>> {
    match descend_to_page(store, index)? {
        Some(page) => Ok(Some(page)),
        None => Ok(pages(store)?.into_iter().nth(index)),
    }
}

fn descend_to_page(store: &Store, mut index: usize) -> Result<Option<Page>> {
    let catalog = store.catalog()?;
    let Some(mut node_id) = catalog.as_dict()?.get(b"Pages").and_then(Object::as_reference) else {
        return Ok(None);
    };
    let mut inherited = Dictionary::new();
    let mut visited = HashSet::new();
    'descend: while visited.insert(node_id.number) {
        store.limits().check_cancelled()?;
        let node = store.get(node_id)?;
        let Ok(dict) = node.as_dict() else { return Ok(None) };
        inherited = with_inherited(store, &inheritable_of(dict), &inherited)?;
        let Some(kids) = store.get_key(dict, b"Kids")? else { return Ok(None) };
        let Ok(kids) = kids.as_array() else { return Ok(None) };
        for kid in kids {
            // A kid held directly is left to the full walk.
            let Some(kid_id) = kid.as_reference() else { return Ok(None) };
            let kid = store.get(kid_id)?;
            let is_null = matches!(kid.as_ref(), Object::Null);
            let empty = Dictionary::new();
            let kid_dict = match kid.as_dict() {
                Ok(kid_dict) => kid_dict,
                // A kid that is null stands as an empty page, as in the full walk.
                Err(_) if is_null => &empty,
                Err(_) => continue,
            };
            let is_leaf = kid_dict.has_type(b"Page") || kid_dict.get(b"Kids").is_none();
            let size = if is_leaf {
                1
            } else {
                let count = store.get_key(kid_dict, b"Count")?.and_then(|count| count.as_integer().ok());
                let Some(count) = count.and_then(|count| usize::try_from(count).ok()) else { return Ok(None) };
                count
            };
            if index >= size {
                index -= size;
                continue;
            }
            if is_leaf {
                if is_null {
                    store.report(Warning::NullPage(kid_id))?;
                }
                return Ok(Some(Page { dict: with_inherited(store, kid_dict, &inherited)?, id: kid_id }));
            }
            node_id = kid_id;
            continue 'descend;
        }
        return Ok(None);
    }
    Ok(None)
}

fn inheritable_of(dict: &Dictionary) -> Dictionary {
    INHERITABLE.iter().filter_map(|&key| Some((Name::from(key), dict.get(key)?.clone()))).collect()
}

/// `dict` with every inheritable key it lacks taken from `inherited`.
/// When both define `/Resources`, missing categories and entries from
/// `inherited` are merged into `dict`'s `/Resources`.
fn with_inherited(store: &Store, dict: &Dictionary, inherited: &Dictionary) -> Result<Dictionary> {
    let mut out = dict.clone();
    for (key, value) in inherited.iter() {
        if out.get(key.as_bytes()).is_none() {
            out.insert(key.clone(), value.clone());
        } else if key.as_bytes() == b"Resources"
            && let Some(child_res) = out.get(b"Resources").cloned()
        {
            let merged = merge_resources(store, &child_res, value)?;
            out.insert(b"Resources", merged);
        }
    }
    Ok(out)
}

/// Merges missing resource categories and entries from `parent` into `child`.
fn merge_resources(store: &Store, child: &Object, parent: &Object) -> Result<Object> {
    let child_resolved = store.resolve(child)?;
    let parent_resolved = store.resolve(parent)?;
    let (Ok(child_dict), Ok(parent_dict)) = (child_resolved.as_dict(), parent_resolved.as_dict()) else {
        return Ok(child.clone());
    };
    let mut merged = child_dict.clone();
    for (category, parent_entry) in parent_dict.iter() {
        let Some(child_entry) = merged.get(category.as_bytes()).cloned() else {
            merged.insert(category.clone(), parent_entry.clone());
            continue;
        };
        let child_sub = store.resolve(&child_entry)?;
        let parent_sub = store.resolve(parent_entry)?;
        if let (Ok(child_sub), Ok(parent_sub)) = (child_sub.as_dict(), parent_sub.as_dict()) {
            let mut sub = child_sub.clone();
            for (name, val) in parent_sub.iter() {
                if sub.get(name.as_bytes()).is_none() {
                    sub.insert(name.clone(), val.clone());
                }
            }
            merged.insert(category.clone(), Object::Dictionary(sub));
        }
    }
    Ok(Object::Dictionary(merged))
}

// ========================================================================
// Page
// ========================================================================

impl Page {
    /// The media box, or US Letter if the page and its ancestors have none
    /// or it is malformed.
    pub fn media_box(&self, store: &Store) -> Result<Rect> {
        Ok(self.rect(store, b"MediaBox")?.unwrap_or(DEFAULT_MEDIA_BOX))
    }

    /// The crop box clipped to the media box, or the media box if there is none.
    pub fn crop_box(&self, store: &Store) -> Result<Rect> {
        let media = self.media_box(store)?;
        Ok(self.rect(store, b"CropBox")?.and_then(|crop| crop.intersect(media)).unwrap_or(media))
    }

    /// The box a viewer shows: the crop box as given,
    /// even where it reaches past the media box, else the media box. An
    /// empty box shows as US Letter, and one under a point wide or tall as
    /// a one point square.
    pub fn view_box(&self, store: &Store) -> Result<Rect> {
        let given = match self.rect(store, b"CropBox")? {
            Some(crop) => Some(crop),
            None => self.rect(store, b"MediaBox")?,
        };
        let shown = given.filter(|rect| rect.width() > 0.0 && rect.height() > 0.0).unwrap_or(DEFAULT_MEDIA_BOX);
        if shown.width() < MIN_VIEW_SIDE || shown.height() < MIN_VIEW_SIDE {
            return Ok(UNIT_BOX);
        }
        Ok(shown)
    }

    /// `/UserUnit`: how many points one unit of the page's space is, 1
    /// unless the page gives a positive number.
    pub fn user_unit(&self, store: &Store) -> Result<f64> {
        let unit = store.get_key(&self.dict, b"UserUnit")?.and_then(|unit| unit.as_number().ok());
        Ok(unit.filter(|&unit| unit > 0.0 && unit.is_finite()).unwrap_or(1.0))
    }

    /// The rotation in degrees: 0, 90, 180 or 270. Values that are not a
    /// multiple of 90 read as 0.
    pub fn rotation(&self, store: &Store) -> Result<u16> {
        let rotate = store.get_key(&self.dict, b"Rotate")?.and_then(|value| value.as_integer().ok()).unwrap_or(0);
        if rotate % RIGHT_ANGLE != 0 {
            return Ok(0);
        }
        Ok(u16::try_from(rotate.rem_euclid(FULL_TURN)).unwrap_or(0))
    }

    fn rect(&self, store: &Store, key: &[u8]) -> Result<Option<Rect>> {
        read_entry(store, &self.dict, key)
    }
}

// ========================================================================
// Rect
// ========================================================================

impl Rect {
    /// The width.
    #[must_use]
    pub fn width(&self) -> f64 {
        self.x1 - self.x0
    }

    /// The height.
    #[must_use]
    pub fn height(&self) -> f64 {
        self.y1 - self.y0
    }

    /// The overlap of two rectangles, if they overlap.
    #[must_use]
    pub fn intersect(self, other: Self) -> Option<Self> {
        let out = Self {
            x0: self.x0.max(other.x0),
            x1: self.x1.min(other.x1),
            y0: self.y0.max(other.y0),
            y1: self.y1.min(other.y1),
        };
        (out.x0 < out.x1 && out.y0 < out.y1).then_some(out)
    }
}
