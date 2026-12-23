//! Destinations and the targets of links and outline items: a page and how
//! to show it, given in place or by a name the catalog maps.

use std::cell::OnceCell;
use std::collections::HashMap;

use crate::internal::core::error::Result;
use crate::internal::core::model::name_tree::{NAMES, tree_pairs};
use crate::internal::core::model::typed::FromObject;
use crate::internal::core::model::{Rect, pages};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString};

// ========================================================================
// Data Structures
// ========================================================================

/// A place in the document: a page, and how to show it.
#[derive(Clone, Debug, PartialEq)]
pub struct Destination {
    /// The page object.
    pub page: ObjectId,
    /// How the page is shown.
    pub view: View,
}

/// What a link or an outline item leads to.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Target {
    /// An action of a kind not read here, by its `/S` name.
    Action(Name),
    /// A place in this document.
    Destination(Destination),
    /// The bytes of a destination's name that the document does not define,
    /// or defines as no place.
    UnresolvedDestination(Vec<u8>),
    /// A web address.
    Uri(String),
}

/// How a destination's page is shown, by the view's name in the file.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum View {
    /// `/Fit`: the whole page in the window.
    Fit,
    /// `/FitB`: the box of the page's contents in the window.
    FitBounds,
    /// `/FitBV`: the contents' height in the window, this left edge at
    /// the window's.
    FitBoundsHeight(Option<f64>),
    /// `/FitBH`: the contents' width in the window, this top edge at the
    /// window's.
    FitBoundsWidth(Option<f64>),
    /// `/FitV`: the page's height in the window, this left edge at the
    /// window's.
    FitHeight(Option<f64>),
    /// `/FitR`: this rectangle in the window.
    FitRect(Rect),
    /// `/FitH`: the page's width in the window, this top edge at the
    /// window's.
    FitWidth(Option<f64>),
    /// `/XYZ`: a point at the window's top left, at a zoom.
    Xyz(Xyz),
}

/// An `/XYZ` view; a part not given keeps the viewer's current one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Xyz {
    /// The left edge shown.
    pub left: Option<f64>,
    /// The top edge shown.
    pub top: Option<f64>,
    /// The zoom, 1 for actual size.
    pub zoom: Option<f64>,
}

/// Finds the destinations of one document, reading its named destinations
/// and its pages once, on first need.
pub(crate) struct Resolver<'a> {
    /// Named destinations, by name or string, as written.
    names: OnceCell<HashMap<Vec<u8>, Object>>,
    /// The page objects in order, for a destination that gives a number.
    pages: OnceCell<Vec<ObjectId>>,
    store: &'a Store,
}

typed_dictionary! {
    /// An action dictionary, as far as targets need it.
    struct Action {
        destination: Option<Object> = b"D",
        kind: Option<Name> = b"S",
        uri: Option<PdfString> = b"URI",
    }
}

typed_dictionary! {
    /// The catalog's maps of named destinations.
    struct CatalogNames {
        /// From names to destinations (PDF 1.1).
        dests: Option<Dictionary> = b"Dests",
        /// The name dictionary, whose `/Dests` tree maps strings.
        names: Option<Dictionary> = b"Names",
    }
}

typed_dictionary! {
    /// The name dictionary, as far as destinations need it.
    struct NameDictionary {
        dests: Option<Dictionary> = b"Dests",
    }
}

// ========================================================================
// Resolver
// ========================================================================

impl<'a> Resolver<'a> {
    pub(crate) fn new(store: &'a Store) -> Self {
        Self { names: OnceCell::new(), pages: OnceCell::new(), store }
    }

    /// The target of an item with the `/Dest` `destination` or the `/A`
    /// `action`; the destination wins, as viewers prefer it. `None` when
    /// neither leads anywhere.
    pub(crate) fn target(&self, destination: Option<&Object>, action: Option<&Dictionary>) -> Result<Option<Target>> {
        if let Some(destination) = destination {
            return self.destination(destination);
        }
        let Some(action) = action else { return Ok(None) };
        let action = Action::read(self.store, action)?;
        let Some(kind) = action.kind else { return Ok(None) };
        Ok(match kind.as_bytes() {
            b"GoTo" => match &action.destination {
                Some(destination) => self.destination(destination)?,
                None => None,
            },
            b"URI" => action.uri.map(|uri| Target::Uri(String::from_utf8_lossy(&uri.bytes).into_owned())),
            _ => Some(Target::Action(kind)),
        })
    }

    /// The target `object` gives as a destination: an array, or a name or
    /// string the catalog maps to one.
    fn destination(&self, object: &Object) -> Result<Option<Target>> {
        let resolved = self.store.resolve(object)?;
        let named = match &*resolved {
            Object::Array(items) => return Ok(self.explicit(items)?.map(Target::Destination)),
            Object::Name(name) => name.as_bytes(),
            Object::String(string) => &string.bytes[..],
            _ => return Ok(None),
        };
        Ok(Some(match self.named(named)? {
            Some(destination) => Target::Destination(destination),
            None => Target::UnresolvedDestination(named.to_vec()),
        }))
    }

    /// The destination the catalog maps `name` to.
    fn named(&self, name: &[u8]) -> Result<Option<Destination>> {
        let Some(value) = self.names()?.get(name) else { return Ok(None) };
        // A named destination is an array, or a dictionary holding one as
        // `/D`; its items may be null, so they are read as they are.
        let mut value = Object::clone(&*self.store.resolve(value)?);
        if let Object::Dictionary(dict) = &value {
            value = match dict.get(b"D") {
                Some(items) => Object::clone(&*self.store.resolve(items)?),
                None => Object::Null,
            };
        }
        match &value {
            Object::Array(items) => self.explicit(items),
            _ => Ok(None),
        }
    }

    /// The destination of an array: a page, by reference or number, then
    /// the view's name and its numbers.
    fn explicit(&self, items: &[Object]) -> Result<Option<Destination>> {
        let Some(first) = items.first() else { return Ok(None) };
        let page = match first.as_reference() {
            Some(page) => page,
            None => match self.store.resolve(first)?.as_integer().ok().and_then(|index| usize::try_from(index).ok()) {
                Some(index) => match self.pages()?.get(index) {
                    Some(&page) => page,
                    None => return Ok(None),
                },
                None => return Ok(None),
            },
        };
        let kind = match items.get(1) {
            Some(kind) => Name::from_object(self.store, kind)?,
            None => None,
        };
        let mut numbers = Vec::with_capacity(items.len().saturating_sub(2));
        for item in items.iter().skip(2) {
            numbers.push(f64::from_object(self.store, item)?);
        }
        let number = |index: usize| numbers.get(index).copied().flatten();
        let view = match kind.as_ref().map(Name::as_bytes) {
            Some(b"XYZ") => View::Xyz(Xyz { left: number(0), top: number(1), zoom: number(2) }),
            Some(b"FitH") => View::FitWidth(number(0)),
            Some(b"FitV") => View::FitHeight(number(0)),
            Some(b"FitB") => View::FitBounds,
            Some(b"FitBH") => View::FitBoundsWidth(number(0)),
            Some(b"FitBV") => View::FitBoundsHeight(number(0)),
            Some(b"FitR") => match (number(0), number(1), number(2), number(3)) {
                (Some(a), Some(b), Some(c), Some(d)) => {
                    View::FitRect(Rect { x0: a.min(c), x1: a.max(c), y0: b.min(d), y1: b.max(d) })
                }
                _ => View::Fit,
            },
            // `/Fit`, and a view no viewer knows, show the whole page.
            Some(_) | None => View::Fit,
        };
        Ok(Some(Destination { page, view }))
    }

    /// The named destinations, read on first need.
    fn names(&self) -> Result<&HashMap<Vec<u8>, Object>> {
        if let Some(names) = self.names.get() {
            return Ok(names);
        }
        let names = read_named_destinations(self.store)?;
        Ok(self.names.get_or_init(|| names))
    }

    /// The page objects in order, read on first need.
    fn pages(&self) -> Result<&[ObjectId]> {
        if let Some(pages) = self.pages.get() {
            return Ok(pages);
        }
        let ids = pages(self.store)?.into_iter().map(|page| page.id).collect();
        Ok(self.pages.get_or_init(|| ids))
    }
}

// ========================================================================
// Named destinations
// ========================================================================

/// Every named destination: the catalog's `/Dests` by name, then the
/// `/Dests` name tree by string.
fn read_named_destinations(store: &Store) -> Result<HashMap<Vec<u8>, Object>> {
    let catalog = store.catalog()?;
    let catalog = CatalogNames::read(store, catalog.as_dict()?)?;
    let mut names: HashMap<Vec<u8>, Object> = HashMap::new();
    if let Some(dests) = &catalog.dests {
        names.extend(dests.iter().map(|(name, value)| (name.as_bytes().to_vec(), value.clone())));
    }
    let tree = match &catalog.names {
        Some(names) => NameDictionary::read(store, names)?.dests,
        None => None,
    };
    for [key, value] in tree.map(|tree| tree_pairs(store, &tree, NAMES)).transpose()?.unwrap_or_default() {
        if let Some(key) = PdfString::from_object(store, &key)? {
            names.entry(key.bytes.to_vec()).or_insert(value);
        }
    }
    Ok(names)
}
