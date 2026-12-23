//! Embedded files, from the catalog's `/Names/EmbeddedFiles` tree, and
//! the portfolio settings of its `/Collection`.

use bytes::Bytes;

use crate::internal::core::error::Result;
use crate::internal::core::filter::{decode, filter_steps};
use crate::internal::core::model::catalog::{edit_catalog, put_sub_dictionary, sub_dictionary};
use crate::internal::core::model::name_tree::{NAMES, tree_pairs};
use crate::internal::core::model::typed::FromObject;
use crate::internal::core::model::{decode_text, encode_text};
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString, Stream};

// ========================================================================
// Data Structures
// ========================================================================

/// One embedded file listed in `/Names/EmbeddedFiles`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedFile {
    /// Optional human-readable description (`/Desc`).
    pub description: Option<String>,
    /// The file's key in the `/Names/EmbeddedFiles` tree, decoded.
    pub key: String,
    /// MIME type from the embedded stream's `/Subtype`, if present.
    pub mime_type: Option<String>,
    /// File name from `/UF` (Unicode), falling back to `/F` or the tree key.
    pub name: String,
    /// Uncompressed size in bytes from `/Params/Size`, if declared.
    pub size: Option<u64>,
    /// Object id of the embedded file stream (`/EF/UF` or `/EF/F`).
    pub stream_id: ObjectId,
}

/// How a portfolio asks to be shown: the catalog's `/Collection`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Portfolio {
    /// The [`EmbeddedFile::key`] of the file shown first (`/D`); `None`
    /// shows the portfolio's own pages.
    pub initial_file: Option<String>,
    /// The layout the files are listed in (`/View`).
    pub view: PortfolioView,
}

/// The layout a portfolio lists its files in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum PortfolioView {
    /// A navigator the portfolio supplies (`/C`, PDF 2.0).
    Custom,
    /// A table of the files and their fields (`/D`), the default.
    #[default]
    Details,
    /// The files are not listed; the initial file fills the window (`/H`).
    Hidden,
    /// A grid of tiles (`/T`).
    Tile,
}

typed_dictionary! {
    /// Catalog entries for embedded files and portfolios.
    struct CatalogEmbedded {
        collection: Option<Dictionary> = b"Collection",
        names: Option<Dictionary> = b"Names",
    }
}

typed_dictionary! {
    /// A collection dictionary, as far as the portfolio's first view needs it.
    struct Collection {
        initial_file: Option<String> = b"D",
        view: Option<Name> = b"View",
    }
}

typed_dictionary! {
    /// The catalog `/Names` dictionary.
    struct NamesDict {
        embedded_files: Option<Dictionary> = b"EmbeddedFiles",
    }
}

typed_dictionary! {
    /// A file specification dictionary (`/Type /Filespec`).
    struct FileSpec {
        description: Option<String> = b"Desc",
        ef: Option<Dictionary> = b"EF",
        file: Option<String> = b"F",
        unicode_file: Option<String> = b"UF",
    }
}

typed_dictionary! {
    /// An embedded file stream's `/Params` dictionary.
    struct EmbeddedParams {
        size: Option<i64> = b"Size",
    }
}

// ========================================================================
// EmbeddedFile
// ========================================================================

impl EmbeddedFile {
    /// Decodes and returns the embedded file's bytes.
    pub fn read_bytes(&self, store: &Store) -> Result<Bytes> {
        let resolved = store.get(self.stream_id)?;
        let stream = resolved.as_stream()?;
        let steps = filter_steps(&stream.dict)?;
        let decoded = decode(stream.data.clone(), &steps, store.limits())?;
        Ok(decoded.data)
    }
}

// ========================================================================
// PortfolioView
// ========================================================================

impl PortfolioView {
    /// The view `/View` names; an unknown name falls back to the default.
    fn from_name(name: &[u8]) -> Self {
        match name {
            b"C" => Self::Custom,
            b"H" => Self::Hidden,
            b"T" => Self::Tile,
            _ => Self::Details,
        }
    }
}

// ========================================================================
// Reading
// ========================================================================

/// The document's portfolio settings, or `None` when it is not a portfolio.
/// Its files are the ones [`embedded_files`] lists.
pub fn portfolio(store: &Store) -> Result<Option<Portfolio>> {
    let catalog = store.catalog()?;
    let Some(collection) = CatalogEmbedded::read(store, catalog.as_dict()?)?.collection else {
        return Ok(None);
    };
    let collection = Collection::read(store, &collection)?;
    let view = collection.view.map_or_else(PortfolioView::default, |name| PortfolioView::from_name(name.as_bytes()));
    Ok(Some(Portfolio { initial_file: collection.initial_file, view }))
}

/// Lists every embedded file in the catalog's `/Names/EmbeddedFiles` tree
/// without decoding the attachment streams.
pub fn embedded_files(store: &Store) -> Result<Vec<EmbeddedFile>> {
    let catalog = store.catalog()?;
    let Some(names) = CatalogEmbedded::read(store, catalog.as_dict()?)?.names else {
        return Ok(Vec::new());
    };
    let Some(tree) = NamesDict::read(store, &names)?.embedded_files else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for [key, value] in tree_pairs(store, &tree, NAMES)? {
        let key = PdfString::from_object(store, &key)?.map(|key| decode_text(&key.bytes)).unwrap_or_default();
        let Some(spec_dict) = Dictionary::from_object(store, &value)? else { continue };
        if let Some(file) = read_file_spec(store, &spec_dict, key)? {
            out.push(file);
        }
    }
    Ok(out)
}

// ========================================================================
// Editing
// ========================================================================

/// Embeds `data` as the file `name`, with an optional `description` and
/// MIME type, and returns the id of its stream. A file already embedded
/// under the same name is replaced.
pub fn add_embedded_file(
    store: &mut Store,
    name: &str,
    data: impl Into<Bytes>,
    description: Option<&str>,
    mime_type: Option<&str>,
) -> Result<ObjectId> {
    let data = data.into();
    let params =
        Dictionary::from_iter([(Name::from(b"Size"), Object::Integer(i64::try_from(data.len()).unwrap_or(i64::MAX)))]);
    let mut stream_dict = Dictionary::from_iter([
        (Name::from(b"Type"), Object::Name(Name::from(b"EmbeddedFile"))),
        (Name::from(b"Params"), Object::Dictionary(params)),
    ]);
    if let Some(mime_type) = mime_type {
        stream_dict.insert(b"Subtype", Name::from(mime_type.as_bytes()));
    }
    let stream_id = store.insert(Object::Stream(Stream::new(stream_dict, data)));
    let file_name = Object::String(encode_text(name));
    let streams = Dictionary::from_iter([
        (Name::from(b"F"), Object::Reference(stream_id)),
        (Name::from(b"UF"), Object::Reference(stream_id)),
    ]);
    let mut spec = Dictionary::from_iter([
        (Name::from(b"Type"), Object::Name(Name::from(b"Filespec"))),
        (Name::from(b"F"), file_name.clone()),
        (Name::from(b"UF"), file_name),
        (Name::from(b"EF"), Object::Dictionary(streams)),
    ]);
    if let Some(description) = description {
        spec.insert(b"Desc", Object::String(encode_text(description)));
    }
    let spec_id = store.insert(Object::Dictionary(spec));
    edit_embedded_files(store, |pairs| {
        pairs.retain(|(key, _)| key != name);
        pairs.push((name.to_owned(), Object::Reference(spec_id)));
    })?;
    Ok(stream_id)
}

/// Removes the embedded file whose [`EmbeddedFile::key`] is `key`;
/// `false` if there was none.
pub fn remove_embedded_file(store: &mut Store, key: &str) -> Result<bool> {
    edit_embedded_files(store, |pairs| {
        let before = pairs.len();
        pairs.retain(|(name, _)| name != key);
        pairs.len() != before
    })
}

/// Applies `change` to the pairs of `/Names/EmbeddedFiles`, by decoded
/// key, and writes the tree again as one leaf, sorted as a name tree is.
fn edit_embedded_files<T>(store: &mut Store, change: impl FnOnce(&mut Vec<(String, Object)>) -> T) -> Result<T> {
    edit_catalog(store, |store, catalog| {
        let (mut names, names_id) = sub_dictionary(store, catalog, b"Names")?;
        let (tree, _) = sub_dictionary(store, &names, b"EmbeddedFiles")?;
        let mut pairs = Vec::new();
        for [key, value] in tree_pairs(store, &tree, NAMES)? {
            let key = PdfString::from_object(store, &key)?.map(|key| decode_text(&key.bytes)).unwrap_or_default();
            pairs.push((key, value));
        }
        let changed = change(&mut pairs);
        let mut leaf: Vec<(PdfString, Object)> =
            pairs.into_iter().map(|(key, value)| (encode_text(&key), value)).collect();
        leaf.sort_by(|(a, _), (b, _)| a.bytes.cmp(&b.bytes));
        let leaf: Vec<Object> = leaf.into_iter().flat_map(|(key, value)| [Object::String(key), value]).collect();
        if leaf.is_empty() {
            names.remove(b"EmbeddedFiles");
        } else {
            names.insert(
                b"EmbeddedFiles",
                Object::Dictionary(Dictionary::from_iter([(Name::from(NAMES), Object::Array(leaf))])),
            );
        }
        put_sub_dictionary(store, catalog, b"Names", names, names_id);
        Ok(changed)
    })
}

fn read_file_spec(store: &Store, spec_dict: &Dictionary, key: String) -> Result<Option<EmbeddedFile>> {
    let spec = FileSpec::read(store, spec_dict)?;
    let Some(ef) = spec.ef else { return Ok(None) };
    let stream_ref = ef.get(b"UF").or_else(|| ef.get(b"F")).and_then(Object::as_reference);
    let Some(stream_id) = stream_ref else { return Ok(None) };
    let name = spec.unicode_file.or(spec.file).unwrap_or_else(|| key.clone());
    let (mime_type, size) = match store.get(stream_id)?.as_stream() {
        Ok(stream) => {
            let mime = stream
                .dict
                .get(b"Subtype")
                .and_then(|value| value.as_name().ok())
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned());
            let size = match store.get_key(&stream.dict, b"Params")? {
                Some(params) => match params.as_dict() {
                    Ok(dict) => EmbeddedParams::read(store, dict)?.size.and_then(|n| u64::try_from(n).ok()),
                    Err(_) => None,
                },
                None => None,
            };
            (mime, size)
        }
        Err(_) => (None, None),
    };
    Ok(Some(EmbeddedFile { description: spec.description, key, mime_type, name, size, stream_id }))
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use crate::internal::core::syntax::StringFormat;

    use super::*;

    #[test]
    fn test_embedded_files_lists_and_reads_attachment_stream_of_a_portfolio() {
        let mut store = Store::new(Limits::default());
        let stream_dict = Dictionary::from_iter([
            (Name::from(b"Subtype"), Object::Name(Name::from(b"text/plain"))),
            (
                Name::from(b"Params"),
                Object::Dictionary(Dictionary::from_iter([(Name::from(b"Size"), Object::Integer(5))])),
            ),
        ]);
        let stream_id = store.insert(Object::Stream(Stream { data: Bytes::from_static(b"hello"), dict: stream_dict }));
        let ef = Dictionary::from_iter([(Name::from(b"UF"), Object::Reference(stream_id))]);
        let spec = Dictionary::from_iter([
            (
                Name::from(b"UF"),
                Object::String(PdfString { bytes: Bytes::from_static(b"note.txt"), format: StringFormat::Literal }),
            ),
            (
                Name::from(b"Desc"),
                Object::String(PdfString { bytes: Bytes::from_static(b"A note"), format: StringFormat::Literal }),
            ),
            (Name::from(b"EF"), Object::Dictionary(ef)),
        ]);
        let tree = Dictionary::from_iter([(
            Name::from(b"Names"),
            Object::Array(vec![
                Object::String(PdfString { bytes: Bytes::from_static(b"note.txt"), format: StringFormat::Literal }),
                Object::Dictionary(spec),
            ]),
        )]);
        let names = Dictionary::from_iter([(Name::from(b"EmbeddedFiles"), Object::Dictionary(tree))]);
        let collection = Dictionary::from_iter([
            (
                Name::from(b"D"),
                Object::String(PdfString { bytes: Bytes::from_static(b"note.txt"), format: StringFormat::Literal }),
            ),
            (Name::from(b"View"), Object::Name(Name::from(b"T"))),
        ]);
        let catalog = Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Catalog"))),
            (Name::from(b"Names"), Object::Dictionary(names)),
            (Name::from(b"Collection"), Object::Dictionary(collection)),
        ]);
        let catalog_id = store.insert(Object::Dictionary(catalog));
        store.set_trailer_key(b"Root", Object::Reference(catalog_id));

        let files = embedded_files(&store).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "note.txt");
        assert_eq!(files[0].description.as_deref(), Some("A note"));
        assert_eq!(files[0].mime_type.as_deref(), Some("text/plain"));
        assert_eq!(files[0].size, Some(5));
        assert_eq!(files[0].read_bytes(&store).unwrap().as_ref(), b"hello");
        let portfolio = portfolio(&store).unwrap().expect("a portfolio");
        assert_eq!(portfolio.view, PortfolioView::Tile);
        assert_eq!(portfolio.initial_file.as_deref(), Some(files[0].key.as_str()));
    }

    #[test]
    fn test_added_files_list_in_name_tree_order_and_one_replaces_or_removes() {
        let mut store = Store::new(Limits::default());
        add_embedded_file(&mut store, "b.txt", b"first".to_vec(), None, None).unwrap();
        add_embedded_file(&mut store, "été.csv", b"x".to_vec(), Some("Résumé"), Some("text/csv")).unwrap();
        add_embedded_file(&mut store, "a.txt", b"second".to_vec(), None, None).unwrap();
        add_embedded_file(&mut store, "b.txt", b"third".to_vec(), None, None).unwrap();
        let files = embedded_files(&store).unwrap();
        let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
        // Sorted by the keys' bytes; the second b.txt replaced the first.
        assert_eq!(names, ["a.txt", "b.txt", "été.csv"]);
        assert_eq!(files[1].read_bytes(&store).unwrap().as_ref(), b"third");
        assert_eq!(
            (files[2].description.as_deref(), files[2].mime_type.as_deref()),
            (Some("Résumé"), Some("text/csv"))
        );
        assert_eq!(files[2].size, Some(1));
        assert!(remove_embedded_file(&mut store, "a.txt").unwrap());
        assert!(!remove_embedded_file(&mut store, "a.txt").unwrap());
        assert!(remove_embedded_file(&mut store, "b.txt").unwrap());
        assert!(remove_embedded_file(&mut store, "été.csv").unwrap());
        // The last removal leaves no empty /Names behind.
        assert!(store.catalog().unwrap().as_dict().unwrap().get(b"Names").is_none());
    }
}
