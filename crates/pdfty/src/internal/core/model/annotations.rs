//! The annotations of a page, read and removed. Creating them, with the
//! appearance streams that draw them, is in the `edit` feature.

use crate::internal::core::error::Result;
use crate::internal::core::model::page_edit::page_id;
use crate::internal::core::model::typed::FromObject;
use crate::internal::core::model::{Page, Rect};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId};

// ========================================================================
// Data Structures
// ========================================================================

/// An annotation of a page, as far as every kind has it.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Annotation {
    /// Who wrote it: `/T`.
    pub author: Option<String>,
    /// Its color, as 1 (gray), 3 (RGB) or 4 (CMYK) components: `/C`.
    pub color: Option<Vec<f64>>,
    /// Its text, shown in a pop-up or, for free text, on the page.
    pub contents: Option<String>,
    /// Its object, by which it is edited or removed; `None` for one held
    /// directly in the page's `/Annots`.
    pub id: Option<ObjectId>,
    /// When it was last changed, as a PDF date string: `/M`.
    pub modified: Option<String>,
    /// The area it covers, in default user space.
    pub rect: Option<Rect>,
    /// Its kind, such as `Text`, `Highlight` or `Link`.
    pub subtype: String,
}

typed_dictionary! {
    /// An annotation dictionary, as far as [`Annotation`] reads it.
    struct AnnotationDict {
        author: Option<String> = b"T",
        color: Option<Vec<f64>> = b"C",
        contents: Option<String> = b"Contents",
        modified: Option<String> = b"M",
        rect: Option<Rect> = b"Rect",
        subtype: Option<Name> = b"Subtype",
    }
}

// ========================================================================
// Reading
// ========================================================================

/// The annotations of `page`, in the order of its `/Annots`, pop-ups
/// included; an entry that is not a dictionary is left out.
pub fn annotations(store: &Store, page: &Page) -> Result<Vec<Annotation>> {
    let Some(entries) = store.get_key(&page.dict, b"Annots")? else { return Ok(Vec::new()) };
    let Ok(entries) = entries.as_array() else { return Ok(Vec::new()) };
    let mut annotations = Vec::with_capacity(entries.len());
    for entry in entries {
        store.limits().check_cancelled()?;
        let Some(dict) = Dictionary::from_object(store, entry)? else { continue };
        let read = AnnotationDict::read(store, &dict)?;
        annotations.push(Annotation {
            author: read.author,
            color: read.color,
            contents: read.contents,
            id: entry.as_reference(),
            modified: read.modified,
            rect: read.rect,
            subtype: read.subtype.map(|name| String::from_utf8_lossy(name.as_bytes()).into_owned()).unwrap_or_default(),
        });
    }
    Ok(annotations)
}

// ========================================================================
// Removing
// ========================================================================

/// Removes the annotation `id` from the page at `index`, with its pop-up.
/// Returns whether the page listed it.
pub fn remove_annotation(store: &mut Store, index: usize, id: ObjectId) -> Result<bool> {
    let page = page_id(store, index)?;
    let mut dict = store.get(page)?.as_dict()?.clone();
    let Some(entries) = store.get_key(&dict, b"Annots")? else { return Ok(false) };
    let Ok(entries) = entries.as_array() else { return Ok(false) };
    let popup = store.get(id)?.as_dict().ok().and_then(|annotation| annotation.get(b"Popup")?.as_reference());
    let kept: Vec<Object> = entries
        .iter()
        .filter(|entry| !matches!(entry.as_reference(), Some(other) if other == id || Some(other) == popup))
        .cloned()
        .collect();
    if kept.len() == entries.len() {
        return Ok(false);
    }
    // An `/Annots` held as an object of its own may be shared by pages:
    // the page gets its own array.
    if kept.is_empty() {
        dict.remove(b"Annots");
    } else {
        dict.insert(b"Annots", Object::Array(kept));
    }
    store.update(page, Object::Dictionary(dict));
    Ok(true)
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use crate::internal::core::model::pages;

    use super::*;

    /// A one-page document whose page lists a note with a pop-up and a
    /// highlight held directly.
    fn annotated() -> (Store, ObjectId, ObjectId) {
        let mut store = Store::new(Limits::default());
        let popup = store.insert(Object::Dictionary(Dictionary::from_iter([(
            Name::from(b"Subtype"),
            Object::Name(Name::from(b"Popup")),
        )])));
        let note = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Text"))),
            (Name::from(b"Rect"), Object::Array([30, 40, 10, 20].map(Object::Integer).to_vec())),
            (Name::from(b"Contents"), Object::String(crate::internal::core::model::encode_text("Check this"))),
            (Name::from(b"C"), Object::Array(vec![Object::Integer(1), Object::Real(0.5), Object::Integer(0)])),
            (Name::from(b"Popup"), Object::Reference(popup)),
        ])));
        let highlight = Object::Dictionary(Dictionary::from_iter([(
            Name::from(b"Subtype"),
            Object::Name(Name::from(b"Highlight")),
        )]));
        let catalog = store.catalog().unwrap();
        let tree = catalog.as_dict().unwrap().get(b"Pages").and_then(Object::as_reference).unwrap();
        let page = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Page"))),
            (Name::from(b"Parent"), Object::Reference(tree)),
            (Name::from(b"Annots"), Object::Array(vec![Object::Reference(note), Object::Reference(popup), highlight])),
        ])));
        let mut root = store.get(tree).unwrap().as_dict().unwrap().clone();
        root.insert(b"Kids", Object::Array(vec![Object::Reference(page)]));
        root.insert(b"Count", Object::Integer(1));
        store.update(tree, Object::Dictionary(root));
        (store, note, popup)
    }

    #[test]
    fn test_annotations_read_their_common_entries_in_page_order() {
        let (store, note, popup) = annotated();
        let read = annotations(&store, &pages(&store).unwrap()[0]).unwrap();
        let kinds: Vec<_> = read.iter().map(|annotation| (annotation.subtype.as_str(), annotation.id)).collect();
        assert_eq!(kinds, [("Text", Some(note)), ("Popup", Some(popup)), ("Highlight", None)]);
        assert_eq!(read[0].contents.as_deref(), Some("Check this"));
        assert_eq!(read[0].rect, Some(Rect { x0: 10.0, x1: 30.0, y0: 20.0, y1: 40.0 }));
        assert_eq!(read[0].color, Some(vec![1.0, 0.5, 0.0]));
    }

    #[test]
    fn test_removing_an_annotation_takes_its_popup_too() {
        let (mut store, note, _) = annotated();
        assert!(remove_annotation(&mut store, 0, note).unwrap());
        let read = annotations(&store, &pages(&store).unwrap()[0]).unwrap();
        assert_eq!(read.iter().map(|annotation| annotation.subtype.as_str()).collect::<Vec<_>>(), ["Highlight"]);
        assert!(!remove_annotation(&mut store, 0, note).unwrap());
    }
}
