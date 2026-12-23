//! The interactive form (AcroForm) of a document: its fields, read with
//! the entries they inherit. Filling and flattening them is in the `edit`
//! feature.

use std::collections::HashSet;

use crate::internal::core::error::Result;
use crate::internal::core::model::typed::{FromObject, read_entry};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId};

// ========================================================================
// Constants
// ========================================================================

/// Field flags, `/Ff`, as bits.
#[cfg(feature = "edit")]
pub(crate) const FLAG_MULTILINE: u32 = 1 << 12;
#[cfg(feature = "edit")]
pub(crate) const FLAG_PASSWORD: u32 = 1 << 13;
pub(crate) const FLAG_RADIO: u32 = 1 << 15;
pub(crate) const FLAG_PUSH_BUTTON: u32 = 1 << 16;
pub(crate) const FLAG_COMBO: u32 = 1 << 17;
#[cfg(feature = "edit")]
pub(crate) const FLAG_COMB: u32 = 1 << 24;
/// How deep the field tree is followed: far past any real form.
const MAX_DEPTH: usize = 64;
/// The appearance state of a button that is off.
pub(crate) const OFF: &[u8] = b"Off";

// ========================================================================
// Data Structures
// ========================================================================

/// What kind of field a field is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldKind {
    /// A box that is on or off.
    CheckBox,
    /// A list that drops down, perhaps also taking typed text.
    ComboBox,
    /// A list showing its choices.
    ListBox,
    /// A button that does something when pressed, holding no value.
    PushButton,
    /// One of a group of buttons, at most one on.
    RadioButton,
    /// A place for a digital signature.
    Signature,
    /// Text typed in.
    Text,
}

/// A field of the form: a leaf of its field tree, holding a value.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FormField {
    /// Its flags, `/Ff`, inherited if it has none of its own.
    pub flags: u32,
    /// Its object, which holds its value.
    pub id: ObjectId,
    /// What kind of field it is.
    pub kind: FieldKind,
    /// Its full name: the names of it and its ancestors, joined by `.`.
    pub name: String,
    /// What it may be set to: a choice field's choices, as shown, or the
    /// states that turn a check box or radio button on.
    pub options: Vec<String>,
    /// Its value: the text, the choice (the first, for a list with several
    /// chosen), or a button's state, `Off` when off.
    pub value: Option<String>,
    /// The widget annotations that show it on pages.
    pub widgets: Vec<ObjectId>,
}

/// A field's entries that its children inherit.
#[derive(Clone, Debug, Default)]
struct Inherited {
    flags: Option<u32>,
    kind: Option<Name>,
    name: String,
    value: Option<Object>,
}

// ========================================================================
// Reading
// ========================================================================

/// The fields of the document's form, in the order of its field tree;
/// empty when it has none.
pub fn form_fields(store: &Store) -> Result<Vec<FormField>> {
    let Some(form) = acro_form(store)? else { return Ok(Vec::new()) };
    let Some(fields) = store.get_key(&form, b"Fields")? else { return Ok(Vec::new()) };
    let Ok(fields) = fields.as_array() else { return Ok(Vec::new()) };
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for field in fields {
        visit(store, field, &Inherited::default(), 0, &mut seen, &mut found)?;
    }
    Ok(found)
}

/// The catalog's `/AcroForm`, if it has one.
pub(crate) fn acro_form(store: &Store) -> Result<Option<Dictionary>> {
    let catalog = store.catalog()?;
    read_entry(store, catalog.as_dict()?, b"AcroForm")
}

/// The states other than `Off` of a widget's normal appearance: those
/// that show its button on.
pub(crate) fn on_states(store: &Store, widget: &Dictionary) -> Result<Vec<Name>> {
    let Some(appearances) = read_entry::<Dictionary>(store, widget, b"AP")? else { return Ok(Vec::new()) };
    let Some(normal) = read_entry::<Dictionary>(store, &appearances, b"N")? else { return Ok(Vec::new()) };
    Ok(normal.iter().map(|(key, _)| key).filter(|key| key.as_bytes() != OFF).cloned().collect())
}

/// Reads the field `object` and its descendants into `found`.
fn visit(
    store: &Store,
    object: &Object,
    parent: &Inherited,
    depth: usize,
    seen: &mut HashSet<ObjectId>,
    found: &mut Vec<FormField>,
) -> Result<()> {
    store.limits().check_cancelled()?;
    let Some(id) = object.as_reference() else { return Ok(()) };
    if depth > MAX_DEPTH || !seen.insert(id) {
        return Ok(());
    }
    let dict = store.get(id)?;
    let Ok(dict) = dict.as_dict() else { return Ok(()) };
    let partial: Option<String> = read_entry(store, dict, b"T")?;
    let name = match (parent.name.is_empty(), partial) {
        (_, None) => parent.name.clone(),
        (true, Some(partial)) => partial,
        (false, Some(partial)) => format!("{}.{partial}", parent.name),
    };
    let flags = read_entry::<i64>(store, dict, b"Ff")?.and_then(|flags| u32::try_from(flags).ok());
    let inherited = Inherited {
        flags: flags.or(parent.flags),
        kind: read_entry(store, dict, b"FT")?.or_else(|| parent.kind.clone()),
        name,
        value: dict.get(b"V").cloned().or_else(|| parent.value.clone()),
    };
    // Children with names of their own are fields; the rest are widgets.
    // Read as written: the references name the kids.
    let kids: Vec<Object> = match store.get_key(dict, b"Kids")? {
        Some(kids) => kids.as_array().map(<[Object]>::to_vec).unwrap_or_default(),
        None => Vec::new(),
    };
    let mut widgets = Vec::new();
    let mut has_fields = false;
    for kid in &kids {
        let Some(kid_id) = kid.as_reference() else { continue };
        let is_field = store.get(kid_id)?.as_dict().is_ok_and(|kid| kid.get(b"T").is_some());
        if is_field {
            has_fields = true;
            visit(store, kid, &inherited, depth + 1, seen, found)?;
        } else {
            widgets.push(kid_id);
        }
    }
    if has_fields {
        return Ok(());
    }
    if kids.is_empty() {
        // A field with no children is its own widget.
        widgets.push(id);
    }
    let Some(kind) = field_kind(inherited.kind.as_ref(), inherited.flags.unwrap_or(0)) else { return Ok(()) };
    let options = match kind {
        FieldKind::CheckBox | FieldKind::RadioButton => {
            let mut states = Vec::new();
            for &widget in &widgets {
                let widget = store.get(widget)?;
                let Ok(widget) = widget.as_dict() else { continue };
                for state in on_states(store, widget)? {
                    let state = String::from_utf8_lossy(state.as_bytes()).into_owned();
                    if !states.contains(&state) {
                        states.push(state);
                    }
                }
            }
            states
        }
        FieldKind::ComboBox | FieldKind::ListBox => {
            choice_options(store, dict)?.into_iter().map(|(_, shown)| shown).collect()
        }
        FieldKind::PushButton | FieldKind::Signature | FieldKind::Text => Vec::new(),
    };
    let value = match &inherited.value {
        Some(value) => value_text(store, value)?,
        None => None,
    };
    found.push(FormField {
        flags: inherited.flags.unwrap_or(0),
        id,
        kind,
        name: inherited.name,
        options,
        value,
        widgets,
    });
    Ok(())
}

/// What kind of field `/FT` and `/Ff` make.
fn field_kind(kind: Option<&Name>, flags: u32) -> Option<FieldKind> {
    Some(match kind?.as_bytes() {
        b"Btn" if flags & FLAG_PUSH_BUTTON != 0 => FieldKind::PushButton,
        b"Btn" if flags & FLAG_RADIO != 0 => FieldKind::RadioButton,
        b"Btn" => FieldKind::CheckBox,
        b"Ch" if flags & FLAG_COMBO != 0 => FieldKind::ComboBox,
        b"Ch" => FieldKind::ListBox,
        b"Sig" => FieldKind::Signature,
        b"Tx" => FieldKind::Text,
        _ => return None,
    })
}

/// A choice field's `/Opt`: each choice as its value and as shown, which
/// differ when it is written as a pair.
pub(crate) fn choice_options(store: &Store, dict: &Dictionary) -> Result<Vec<(String, String)>> {
    let options: Vec<Object> = read_entry(store, dict, b"Opt")?.unwrap_or_default();
    let mut choices = Vec::with_capacity(options.len());
    for option in &options {
        if let Some(text) = String::from_object(store, option)? {
            choices.push((text.clone(), text));
        } else if let Some(pair) = <Vec<Object>>::from_object(store, option)?
            && let [value, shown] = &pair[..]
            && let (Some(value), Some(shown)) = (String::from_object(store, value)?, String::from_object(store, shown)?)
        {
            choices.push((value, shown));
        }
    }
    Ok(choices)
}

/// A value as text: a string decoded, a name as written, or the first of
/// an array.
fn value_text(store: &Store, value: &Object) -> Result<Option<String>> {
    let resolved = store.resolve(value)?;
    Ok(match &*resolved {
        Object::Name(name) => Some(String::from_utf8_lossy(name.as_bytes()).into_owned()),
        Object::Array(items) => match items.first() {
            Some(first) => value_text(store, first)?,
            None => None,
        },
        _ => String::from_object(store, value)?,
    })
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use crate::internal::core::model::encode_text;

    use super::*;

    fn text(value: &str) -> Object {
        Object::String(encode_text(value))
    }

    fn name(value: &[u8]) -> Object {
        Object::Name(Name::from(value))
    }

    /// A form with a text field under a parent, a check box with its two
    /// states, and a combo box whose choices are pairs.
    fn sample_form() -> Store {
        let mut store = Store::new(Limits::default());
        let on =
            store.insert(Object::Stream(crate::internal::core::syntax::Stream::new(Dictionary::new(), Vec::new())));
        let street = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"T"), text("street")),
            (Name::from(b"Subtype"), name(b"Widget")),
            (Name::from(b"V"), text("Main St")),
        ])));
        let address = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"T"), text("address")),
            (Name::from(b"FT"), name(b"Tx")),
            (Name::from(b"Kids"), Object::Array(vec![Object::Reference(street)])),
        ])));
        let normal = Dictionary::from_iter([
            (Name::from(b"Yes"), Object::Reference(on)),
            (Name::from(b"Off"), Object::Reference(on)),
        ]);
        let agree = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"T"), text("agree")),
            (Name::from(b"FT"), name(b"Btn")),
            (Name::from(b"V"), name(b"Off")),
            (Name::from(b"Subtype"), name(b"Widget")),
            (
                Name::from(b"AP"),
                Object::Dictionary(Dictionary::from_iter([(Name::from(b"N"), Object::Dictionary(normal))])),
            ),
        ])));
        let pairs =
            vec![Object::Array(vec![text("fr"), text("France")]), Object::Array(vec![text("vn"), text("Vietnam")])];
        let country = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"T"), text("country")),
            (Name::from(b"FT"), name(b"Ch")),
            (Name::from(b"Ff"), Object::Integer(i64::from(FLAG_COMBO))),
            (Name::from(b"Opt"), Object::Array(pairs)),
            (Name::from(b"V"), text("vn")),
            (Name::from(b"Subtype"), name(b"Widget")),
        ])));
        let form = Dictionary::from_iter([(
            Name::from(b"Fields"),
            Object::Array(vec![Object::Reference(address), Object::Reference(agree), Object::Reference(country)]),
        )]);
        let catalog = store.catalog().unwrap().as_dict().unwrap().clone();
        let catalog_id = store.trailer().get(b"Root").and_then(Object::as_reference).unwrap();
        let mut catalog = catalog;
        catalog.insert(b"AcroForm", Object::Dictionary(form));
        store.update(catalog_id, Object::Dictionary(catalog));
        store
    }

    #[test]
    fn test_fields_read_full_names_inherited_kinds_and_values() {
        let store = sample_form();
        let fields = form_fields(&store).unwrap();
        let read: Vec<_> =
            fields.iter().map(|field| (field.name.as_str(), field.kind, field.value.as_deref())).collect();
        assert_eq!(
            read,
            [
                ("address.street", FieldKind::Text, Some("Main St")),
                ("agree", FieldKind::CheckBox, Some("Off")),
                ("country", FieldKind::ComboBox, Some("vn")),
            ]
        );
        assert_eq!(fields[1].options, ["Yes"]);
        assert_eq!(fields[2].options, ["France", "Vietnam"]);
        // A field with no children is its own widget.
        assert_eq!(fields[1].widgets, [fields[1].id]);
    }
}
