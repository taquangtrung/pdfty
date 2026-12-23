//! The object store: every object a reader asks for comes from here.
//!
//! The store answers from the changed objects first, then the objects
//! already loaded, then parses from the file. Objects are loaded lazily and
//! cached, so opening a file reads only its cross-reference data; a cache
//! at its cap is cleared, so memory stays bounded however much of a file
//! is read, and the objects callers hold stay alive. When an
//! object is not where the cross-reference data says, the file is scanned
//! once and the object is taken from what the scan found.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use bytes::Bytes;

use crate::internal::core::crypt::{ObjectCipher, SecurityHandler, StandardHandler};
use crate::internal::core::error::{Diagnostics, Error, Result, Warning, XrefError};
use crate::internal::core::limits::Limits;
use crate::internal::core::model::FontSource;
use crate::internal::core::source::DataSource;
use crate::internal::core::syntax::lexer::is_whitespace;
use crate::internal::core::syntax::object_stream::ObjectStream;
use crate::internal::core::syntax::reader::ObjectReader;
use crate::internal::core::syntax::{
    CompressedEntry, Dictionary, Name, Object, ObjectId, Xref, XrefEntry, read_xref, rebuild_xref,
};

// ========================================================================
// Constants
// ========================================================================

/// Attributes a page inherits from its ancestors when it lacks them.
pub(crate) const INHERITABLE: [&[u8]; 4] = [b"CropBox", b"MediaBox", b"Resources", b"Rotate"];
/// The highest object number kept from a file: the largest PDF integer most
/// readers hold, which leaves room above it to number new objects without
/// overflow. An object numbered past it is dropped as if absent.
const MAX_OBJECT_NUMBER: u32 = 0x7FFF_FFFF;
const MAX_PARENT_CHAIN: usize = 64;
const MAX_REFERENCE_CHAIN: usize = 32;
const XREF_PROBE_LEN: usize = 64;
/// The most derived values a store keeps; past it they are all forgotten,
/// so the ones still in use are made once more and kept, not every time.
const MAX_DERIVED: usize = 1 << 16;
/// The head of the list of free objects, which no object ever has as its
/// id: it stands for the document in [`Store::shared`].
#[cfg(feature = "content")]
const NO_OBJECT: ObjectId = ObjectId::new(0, u16::MAX);

// ========================================================================
// Data Structures
// ========================================================================

/// How a file is opened: start from [`OpenOptions::default`] and change
/// what matters, by field or with the `with_` methods.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct OpenOptions {
    /// Fonts for the fonts the file does not embed; pdfty's own
    /// substitutes without one.
    pub font_source: Option<Arc<dyn FontSource>>,
    /// Security handlers besides the standard one, chosen by the `/Filter`
    /// of an encrypted file; one named `Standard` replaces the built-in.
    pub handlers: Vec<Arc<dyn SecurityHandler>>,
    /// The caps the read runs under.
    pub limits: Limits,
    /// The user or owner password of an encrypted file; the empty password
    /// is tried when this is `None`.
    pub password: Option<Vec<u8>>,
    /// Whether every repair is an error instead of a warning.
    pub strict: bool,
}

/// The values a store keeps for [`Store::derived`].
#[derive(Default)]
struct DerivedCache {
    /// What the values that are weighed weigh together.
    bytes: u64,
    values: HashMap<(ObjectId, TypeId), DerivedValue>,
}

struct DerivedValue {
    /// What it weighs; 0 for a value only counted.
    bytes: u64,
    value: Arc<dyn Any + Send + Sync>,
}

/// The objects of one document: loaded from the file, changed, or new.
pub struct Store {
    changes: BTreeMap<u32, Change>,
    cipher: Option<ObjectCipher>,
    /// Values readers made from objects, by object and the value's type.
    derived: RwLock<DerivedCache>,
    diagnostics: Diagnostics,
    encrypt_number: Option<u32>,
    font_source: Option<Arc<dyn FontSource>>,
    limits: Limits,
    loaded: RwLock<HashMap<u32, Arc<Object>>>,
    next_number: u32,
    object_streams: RwLock<ObjectStreamCache>,
    rebuilt: OnceLock<Option<Xref>>,
    source: Box<dyn DataSource>,
    trailer_changed: bool,
    xref: Xref,
    xref_was_rebuilt: bool,
}

/// The object streams read so far, and the decoded bytes they hold.
#[derive(Debug, Default)]
struct ObjectStreamCache {
    /// The decoded bytes the streams hold together.
    bytes: usize,
    /// The streams read, by object number.
    streams: HashMap<u32, Arc<ObjectStream>>,
}

/// An object resolved from a reference, or the object itself.
#[derive(Debug)]
pub enum Resolved<'a> {
    /// The object was direct.
    Direct(&'a Object),
    /// The object came from the store.
    Indirect(Arc<Object>),
}

/// A change made to an object since the file was opened.
#[derive(Clone, Debug)]
pub(crate) enum Change {
    Deleted,
    Updated(Arc<Object>),
}

// ========================================================================
// OpenOptions
// ========================================================================

impl OpenOptions {
    /// Sets [`Self::font_source`].
    #[must_use]
    pub fn with_font_source(mut self, source: Arc<dyn FontSource>) -> Self {
        self.font_source = Some(source);
        self
    }

    /// Adds a security handler, tried before those added earlier.
    #[must_use]
    pub fn with_handler(mut self, handler: Arc<dyn SecurityHandler>) -> Self {
        self.handlers.insert(0, handler);
        self
    }

    setters! {
        /// Sets [`Self::limits`].
        with_limits: limits: Limits;
        /// Sets [`Self::password`].
        with_password: password: Option<Vec<u8>>;
        /// Sets [`Self::strict`].
        with_strict: strict: bool;
    }
}

// ========================================================================
// DerivedCache
// ========================================================================

impl DerivedCache {
    /// Keeps `value`, which fits `budget`. A full cache is cleared, not
    /// closed: a document with more objects than it holds would otherwise
    /// stop caching after its first few hundred pages.
    fn insert(&mut self, key: (ObjectId, TypeId), value: DerivedValue, budget: u64) {
        if self.values.len() >= MAX_DERIVED {
            *self = Self::default();
        }
        if value.bytes > 0 && self.bytes.saturating_add(value.bytes) > budget {
            self.values.retain(|_, kept| kept.bytes == 0);
            self.bytes = 0;
        }
        self.bytes += value.bytes;
        // Two threads may have made the same value.
        if let Some(replaced) = self.values.insert(key, value) {
            self.bytes -= replaced.bytes;
        }
    }
}

// ========================================================================
// Store
// ========================================================================

impl Store {
    // --------------------------------------------------------------------
    // Opening
    // --------------------------------------------------------------------

    /// Opens a document from `source`, reading only its cross-reference data.
    pub fn open(source: impl DataSource + 'static, options: OpenOptions) -> Result<Self> {
        let source: Box<dyn DataSource> = Box::new(source);
        let diagnostics = Diagnostics::new(options.strict, options.limits.max_warnings);
        let reader = ObjectReader { diagnostics: &diagnostics, limits: &options.limits, source: source.as_ref() };
        let (xref, xref_was_rebuilt) = match read_xref(&reader) {
            Ok(xref) if xref.root().is_some() => (xref, false),
            Ok(_) => {
                diagnostics.report(Warning::RebuiltXref("the trailer has no /Root".to_owned()))?;
                (rebuild_xref(&reader)?, true)
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(error) => {
                diagnostics.report(Warning::RebuiltXref(error.to_string()))?;
                (rebuild_xref(&reader)?, true)
            }
        };
        if xref.root().is_none() && xref.orphan_pages.is_empty() {
            return Err(Error::Xref(XrefError::NoCatalog));
        }
        let mut store = Self::from_parts(source, diagnostics, options.limits, xref, xref_was_rebuilt);
        store.font_source = options.font_source;
        let standard: Arc<dyn SecurityHandler> =
            Arc::new(StandardHandler::new(options.password.clone().unwrap_or_default()));
        let handlers: Vec<_> = options.handlers.iter().cloned().chain([standard]).collect();
        store.set_up_decryption(&handlers)?;
        if store.xref_was_rebuilt && store.cipher.is_some() {
            store.index_object_streams()?;
        }
        if store.xref.root().is_none() {
            store.rebuild_catalog()?;
        }
        Ok(store)
    }

    /// Adds the members of every object stream to a rebuilt
    /// cross-reference table, where the scan could not read them while
    /// they were still encrypted. A member also found in the file keeps
    /// that entry.
    fn index_object_streams(&mut self) -> Result<()> {
        let streams: Vec<ObjectId> = self
            .xref
            .entries
            .iter()
            .filter_map(|(&number, entry)| match entry {
                XrefEntry::InFile(entry) => Some(ObjectId::new(number, entry.generation)),
                XrefEntry::Compressed(_) | XrefEntry::Free => None,
            })
            .collect();
        for id in streams {
            self.limits.check_cancelled()?;
            let Ok(object) = self.get(id) else { continue };
            let Ok(stream) = object.as_stream() else { continue };
            if !stream.dict.has_type(b"ObjStm") {
                continue;
            }
            let Ok(parsed) = ObjectStream::parse(stream, &self.limits) else { continue };
            for (index, member) in parsed.members().iter().enumerate() {
                if member.number > MAX_OBJECT_NUMBER {
                    continue;
                }
                let index = u32::try_from(index).unwrap_or(u32::MAX);
                let entry = XrefEntry::Compressed(CompressedEntry { index, stream: id.number });
                self.xref.entries.entry(member.number).or_insert(entry);
                self.next_number = self.next_number.max(member.number + 1);
            }
        }
        Ok(())
    }

    /// Builds a new catalog and a flat page tree over the pages a repair
    /// found, for a file whose catalog was lost. The pages keep their
    /// object-number order, the best guess at their original order.
    fn rebuild_catalog(&mut self) -> Result<()> {
        let pages = std::mem::take(&mut self.xref.orphan_pages);
        self.diagnostics
            .report(Warning::RebuiltXref(format!("the catalog was lost; {} pages were recovered", pages.len())))?;
        let tree = self.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Pages"))),
            (Name::from(b"Kids"), Object::Array(pages.iter().copied().map(Object::Reference).collect())),
            (Name::from(b"Count"), Object::Integer(i64::try_from(pages.len()).unwrap_or(i64::MAX))),
        ])));
        for &page in &pages {
            self.adopt_page(page, tree)?;
        }
        let catalog = self.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Catalog"))),
            (Name::from(b"Pages"), Object::Reference(tree)),
        ])));
        self.set_trailer_key(b"Root", Object::Reference(catalog));
        Ok(())
    }

    /// Creates an empty document: a catalog and a page tree with no pages.
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        let diagnostics = Diagnostics::new(false, limits.max_warnings);
        let mut store = Self::from_parts(Box::new(Bytes::new()), diagnostics, limits, Xref::default(), false);
        let pages = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Pages"))),
            (Name::from(b"Kids"), Object::Array(Vec::new())),
            (Name::from(b"Count"), Object::Integer(0)),
        ])));
        let catalog = store.insert(Object::Dictionary(Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Catalog"))),
            (Name::from(b"Pages"), Object::Reference(pages)),
        ])));
        store.set_trailer_key(b"Root", Object::Reference(catalog));
        store
    }

    fn from_parts(
        source: Box<dyn DataSource>,
        diagnostics: Diagnostics,
        limits: Limits,
        mut xref: Xref,
        xref_was_rebuilt: bool,
    ) -> Self {
        xref.entries.retain(|&number, _| number <= MAX_OBJECT_NUMBER);
        let next_number = xref.entries.keys().next_back().map_or(1, |last| last + 1);
        let rebuilt = OnceLock::new();
        if xref_was_rebuilt {
            // The scan already happened; a failed lookup has nothing more to try.
            rebuilt.get_or_init(|| None);
        }
        Self {
            changes: BTreeMap::new(),
            cipher: None,
            derived: RwLock::default(),
            diagnostics,
            encrypt_number: None,
            font_source: None,
            limits,
            loaded: RwLock::default(),
            next_number,
            object_streams: RwLock::default(),
            rebuilt,
            source,
            trailer_changed: false,
            xref,
            xref_was_rebuilt,
        }
    }

    /// Moves page `id` under the new page tree node `tree`, first copying in
    /// the inheritable attributes it lacks from the ancestors its old
    /// `/Parent` chain still reaches.
    fn adopt_page(&mut self, id: ObjectId, tree: ObjectId) -> Result<()> {
        let page = self.get(id)?;
        let Ok(dict) = page.as_dict() else { return Ok(()) };
        let mut filled = dict.clone();
        let mut parent = dict.get(b"Parent").and_then(Object::as_reference);
        for _ in 0..MAX_PARENT_CHAIN {
            let Some(parent_id) = parent else { break };
            let node = self.get(parent_id)?;
            let Ok(node) = node.as_dict() else { break };
            for key in INHERITABLE {
                if filled.get(key).is_none()
                    && let Some(value) = node.get(key)
                {
                    filled.insert(key, value.clone());
                }
            }
            parent = node.get(b"Parent").and_then(Object::as_reference);
        }
        filled.insert(b"Parent", Object::Reference(tree));
        self.update(id, Object::Dictionary(filled));
        Ok(())
    }

    /// Reads `/Encrypt`, if there is one, and finds the file key with the
    /// handler it names.
    fn set_up_decryption(&mut self, handlers: &[Arc<dyn SecurityHandler>]) -> Result<()> {
        let Some(encrypt) = self.xref.trailer.get(b"Encrypt").cloned() else { return Ok(()) };
        self.encrypt_number = encrypt.as_reference().map(|id| id.number);
        let encrypt = self.resolve(&encrypt)?;
        let encrypt = self.resolve_encrypt_dict(encrypt.as_dict()?)?;
        let id = match self.xref.trailer.get(b"ID").and_then(|id| id.as_array().ok()).and_then(<[Object]>::first) {
            Some(Object::String(first)) => first.bytes.to_vec(),
            Some(_) | None => Vec::new(),
        };
        self.cipher = Some(ObjectCipher::new(&encrypt, &id, handlers)?);
        // Objects loaded to read /Encrypt were not decrypted; drop all but it.
        let keep = self.encrypt_number;
        self.loaded.write().unwrap_or_else(PoisonError::into_inner).retain(|&number, _| Some(number) == keep);
        self.forget_derived();
        Ok(())
    }

    /// Resolves indirect entries inside `/Encrypt`, including `/CF` and each
    /// crypt filter dictionary within it, so handlers read direct objects.
    fn resolve_encrypt_dict(&self, encrypt: &Dictionary) -> Result<Dictionary> {
        let mut resolved = Dictionary::new();
        for (key, value) in encrypt.iter() {
            let value = self.resolve(value)?;
            if key.as_bytes() == b"CF"
                && let Ok(cf) = value.as_dict()
            {
                let mut filters = Dictionary::new();
                for (name, filter) in cf.iter() {
                    filters.insert(name.clone(), Object::clone(&*self.resolve(filter)?));
                }
                resolved.insert(key.clone(), Object::Dictionary(filters));
            } else {
                resolved.insert(key.clone(), Object::clone(&*value));
            }
        }
        Ok(resolved)
    }

    /// Whether the file is encrypted.
    #[must_use]
    pub fn is_encrypted(&self) -> bool {
        self.cipher.is_some()
    }

    // --------------------------------------------------------------------
    // Reading
    // --------------------------------------------------------------------

    /// The object `id`, or null if the file does not have it.
    pub fn get(&self, id: ObjectId) -> Result<Arc<Object>> {
        self.limits.check_cancelled()?;
        match self.changes.get(&id.number) {
            Some(Change::Updated(object)) => return Ok(Arc::clone(object)),
            Some(Change::Deleted) => return Ok(Arc::new(Object::Null)),
            None => {}
        }
        if let Some(object) = self.loaded.read().unwrap_or_else(PoisonError::into_inner).get(&id.number) {
            return Ok(Arc::clone(object));
        }
        let object = Arc::new(self.load(id.number)?);
        // A cache at its cap is cleared, not closed: a file with more
        // objects than the cap is cached past its first pages as well.
        if self.loaded.read().unwrap_or_else(PoisonError::into_inner).len() >= self.limits.max_cached_objects {
            self.loaded.write().unwrap_or_else(PoisonError::into_inner).clear();
        }
        self.loaded.write().unwrap_or_else(PoisonError::into_inner).insert(id.number, Arc::clone(&object));
        Ok(object)
    }

    /// The value `derive` makes from object `id`, made once and shared:
    /// readers that turn an object into something costly, such as a
    /// parsed function, ask here so that every use of the object reuses
    /// it. A failure is not kept, and any edit to the store forgets every
    /// value, as one may have read other objects too.
    pub fn derived<T: Any + Send + Sync>(&self, id: ObjectId, derive: impl FnOnce() -> Result<T>) -> Result<Arc<T>> {
        self.derived_within(id, 0, |_| 0, derive)
    }

    /// The one `T` readers of this document share, made empty when first
    /// asked for and, as [`Self::derived`] values are, forgotten on an edit.
    #[cfg(feature = "content")]
    pub(crate) fn shared<T: Any + Default + Send + Sync>(&self) -> Arc<T> {
        self.derived(NO_OBJECT, || Ok(T::default())).unwrap_or_default()
    }

    /// As [`Self::derived`], for values large enough to `weigh`: those kept
    /// weigh at most `budget` bytes together.
    pub(crate) fn derived_within<T: Any + Send + Sync>(
        &self,
        id: ObjectId,
        budget: u64,
        weigh: impl FnOnce(&T) -> u64,
        derive: impl FnOnce() -> Result<T>,
    ) -> Result<Arc<T>> {
        let key = (id, TypeId::of::<T>());
        let kept = |cache: &DerivedCache| cache.values.get(&key).map(|known| Arc::clone(&known.value));
        let known = kept(&self.derived.read().unwrap_or_else(PoisonError::into_inner));
        if let Some(value) = known.and_then(|value| value.downcast::<T>().ok()) {
            return Ok(value);
        }
        let value = Arc::new(derive()?);
        let bytes = weigh(&value);
        if bytes <= budget {
            let mut derived = self.derived.write().unwrap_or_else(PoisonError::into_inner);
            derived.insert(key, DerivedValue { bytes, value: Arc::clone(&value) as Arc<_> }, budget);
        }
        Ok(value)
    }

    /// Follows `object` if it is a reference, through chains of references.
    pub fn resolve<'a>(&self, object: &'a Object) -> Result<Resolved<'a>> {
        let Some(mut id) = object.as_reference() else {
            return Ok(Resolved::Direct(object));
        };
        for _ in 0..MAX_REFERENCE_CHAIN {
            let target = self.get(id)?;
            match target.as_reference() {
                Some(next) => id = next,
                None => return Ok(Resolved::Indirect(target)),
            }
        }
        Ok(Resolved::Indirect(Arc::new(Object::Null)))
    }

    /// The value of `key` in `dict`, resolved, or `None` if absent or null.
    pub fn get_key<'a>(&self, dict: &'a Dictionary, key: &[u8]) -> Result<Option<Resolved<'a>>> {
        let Some(value) = dict.get(key) else { return Ok(None) };
        let resolved = self.resolve(value)?;
        Ok((*resolved != Object::Null).then_some(resolved))
    }

    /// The trailer dictionary.
    #[must_use]
    pub fn trailer(&self) -> &Dictionary {
        &self.xref.trailer
    }

    /// The document catalog.
    pub fn catalog(&self) -> Result<Arc<Object>> {
        let root = self.xref.root().ok_or(Error::Xref(XrefError::NoRoot))?;
        let catalog = self.get(root)?;
        catalog.as_dict()?;
        Ok(catalog)
    }

    /// The ids of every object in use, from the file and added since.
    #[must_use]
    pub fn object_ids(&self) -> BTreeSet<ObjectId> {
        let mut ids: BTreeSet<ObjectId> = self
            .xref
            .entries
            .iter()
            .filter_map(|(&number, entry)| match entry {
                XrefEntry::InFile(entry) => Some(ObjectId::new(number, entry.generation)),
                XrefEntry::Compressed(_) => Some(ObjectId::new(number, 0)),
                XrefEntry::Free => None,
            })
            .filter(|id| id.number != 0)
            .collect();
        for (&number, change) in &self.changes {
            let id = ObjectId::new(number, self.generation_of(number));
            match change {
                Change::Deleted => ids.remove(&id),
                Change::Updated(_) => ids.insert(id),
            };
        }
        ids
    }

    /// The warnings raised so far.
    #[must_use]
    pub fn warnings(&self) -> Vec<Warning> {
        self.diagnostics.warnings()
    }

    /// How many warnings were not kept: repeats of the one before them,
    /// and those past the cap.
    #[must_use]
    pub fn omitted_warnings(&self) -> u64 {
        self.diagnostics.omitted()
    }

    /// Records a warning found while reading this document's content, or
    /// fails with it in strict mode.
    pub fn report(&self, warning: Warning) -> Result<()> {
        self.diagnostics.report(warning)
    }

    /// Whether the cross-reference data had to be rebuilt by scanning.
    #[must_use]
    pub fn is_repaired(&self) -> bool {
        self.xref_was_rebuilt || self.rebuilt.get().is_some_and(Option::is_some)
    }

    /// The caps this document is read under.
    #[must_use]
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// The caller's fonts for the fonts the file does not embed.
    #[must_use]
    pub fn font_source(&self) -> Option<&dyn FontSource> {
        self.font_source.as_deref()
    }

    /// Sets [`Self::font_source`], as [`OpenOptions::with_font_source`]
    /// does for a file being opened.
    pub fn set_font_source(&mut self, source: Arc<dyn FontSource>) {
        self.font_source = Some(source);
        self.forget_derived();
    }

    pub(crate) fn source(&self) -> &dyn DataSource {
        self.source.as_ref()
    }

    pub(crate) fn xref(&self) -> &Xref {
        &self.xref
    }

    pub(crate) fn changes(&self) -> &BTreeMap<u32, Change> {
        &self.changes
    }

    /// The cipher of an encrypted file, which an incremental update encrypts
    /// what it adds with; `None` for a file in the clear.
    pub(crate) fn cipher(&self) -> Option<&ObjectCipher> {
        self.cipher.as_ref()
    }

    /// The object holding `/Encrypt`, which is written in the clear.
    pub(crate) fn encrypt_number(&self) -> Option<u32> {
        self.encrypt_number
    }

    pub(crate) fn next_number(&self) -> u32 {
        self.next_number
    }

    pub(crate) fn trailer_changed(&self) -> bool {
        self.trailer_changed
    }

    /// Whether the newest cross-reference section is a stream.
    pub(crate) fn xref_is_stream(&self) -> Result<bool> {
        let Some(startxref) = self.xref.startxref else { return Ok(false) };
        let head = self.source.read_at(startxref, XREF_PROBE_LEN)?;
        let start = head.iter().take_while(|&&byte| is_whitespace(byte)).count();
        Ok(!head[start..].starts_with(b"xref"))
    }

    pub(crate) fn generation_of(&self, number: u32) -> u16 {
        match self.xref.entries.get(&number) {
            Some(XrefEntry::InFile(entry)) => entry.generation,
            Some(XrefEntry::Compressed(_) | XrefEntry::Free) | None => 0,
        }
    }

    // --------------------------------------------------------------------
    // Editing
    // --------------------------------------------------------------------

    /// Adds a new object and returns its id.
    pub fn insert(&mut self, object: Object) -> ObjectId {
        self.forget_derived();
        let number = self.next_number;
        self.next_number = number.saturating_add(1);
        self.changes.insert(number, Change::Updated(Arc::new(object)));
        ObjectId::new(number, 0)
    }

    /// Replaces object `id`.
    pub fn update(&mut self, id: ObjectId, object: Object) {
        self.forget_derived();
        self.next_number = self.next_number.max(id.number.saturating_add(1));
        self.changes.insert(id.number, Change::Updated(Arc::new(object)));
    }

    /// Deletes object `id`.
    pub fn delete(&mut self, id: ObjectId) {
        self.forget_derived();
        self.changes.insert(id.number, Change::Deleted);
    }

    fn forget_derived(&mut self) {
        *self.derived.get_mut().unwrap_or_else(PoisonError::into_inner) = DerivedCache::default();
    }

    /// Sets a trailer key, such as `/Info`.
    pub fn set_trailer_key(&mut self, key: &[u8], value: Object) {
        self.trailer_changed = true;
        self.xref.trailer.insert(key, value);
    }

    // --------------------------------------------------------------------
    // Loading
    // --------------------------------------------------------------------

    fn reader(&self) -> ObjectReader<'_> {
        ObjectReader { diagnostics: &self.diagnostics, limits: &self.limits, source: self.source.as_ref() }
    }

    fn load(&self, number: u32) -> Result<Object> {
        match self.load_from(&self.xref, number) {
            Ok(Some(object)) => return Ok(object),
            Ok(None) => return Ok(Object::Null),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(Error::Limit(limit)) => return Err(Error::Limit(limit)),
            Err(_) => {}
        }
        self.diagnostics.report(Warning::MisplacedObject(ObjectId::new(number, self.generation_of(number))))?;
        match self.rebuilt_xref() {
            Some(rebuilt) => Ok(self.load_from(rebuilt, number).ok().flatten().unwrap_or(Object::Null)),
            None => Ok(Object::Null),
        }
    }

    /// Loads object `number` through `xref`; `Ok(None)` when it is free or
    /// absent, and an error when it is not where `xref` says.
    fn load_from(&self, xref: &Xref, number: u32) -> Result<Option<Object>> {
        match xref.entries.get(&number) {
            None | Some(XrefEntry::Free) => Ok(None),
            Some(XrefEntry::InFile(entry)) => {
                let indirect = self.reader().read_indirect(entry.offset, &|id| self.load_length(xref, id))?;
                if indirect.id.number != number {
                    return Err(Error::Xref(XrefError::ObjectNotAtOffset(number)));
                }
                Ok(Some(self.decrypted(indirect.id, indirect.object)?))
            }
            Some(XrefEntry::Compressed(entry)) => {
                let stream = self.object_stream(xref, entry.stream)?;
                let index = usize::try_from(entry.index).unwrap_or(usize::MAX);
                // Trust the stream's own header if the index disagrees with it.
                let index = match stream.members().get(index) {
                    Some(member) if member.number == number => index,
                    Some(_) | None => stream
                        .members()
                        .iter()
                        .position(|member| member.number == number)
                        .ok_or(Error::Xref(XrefError::ObjectNotInStream(number)))?,
                };
                stream.object_at(index, &self.limits).map(Some)
            }
        }
    }

    /// Reads a stream's `/Length` that is a reference, without resolving any
    /// length in turn, so a length that refers to itself cannot loop. A
    /// length kept in an object stream is read from that stream.
    fn load_length(&self, xref: &Xref, id: ObjectId) -> Option<i64> {
        let changed = matches!(self.changes.get(&id.number), Some(Change::Updated(_)));
        match xref.entries.get(&id.number) {
            Some(XrefEntry::Compressed(entry)) if !changed => {
                let stream = self.object_stream(xref, entry.stream).ok()?;
                let index = stream.members().iter().position(|member| member.number == id.number)?;
                stream.object_at(index, &self.limits).ok()?.as_integer().ok()
            }
            Some(_) | None => self.load_direct_length(xref, id),
        }
    }

    /// Reads a `/Length` from the edits or the file, never from an object
    /// stream. An object stream's own length is read this way, so a length
    /// kept inside the stream it measures cannot loop.
    fn load_direct_length(&self, xref: &Xref, id: ObjectId) -> Option<i64> {
        if let Some(Change::Updated(object)) = self.changes.get(&id.number) {
            return object.as_integer().ok();
        }
        match xref.entries.get(&id.number)? {
            XrefEntry::InFile(entry) => {
                self.reader().read_indirect(entry.offset, &|_| None).ok()?.object.as_integer().ok()
            }
            XrefEntry::Compressed(_) | XrefEntry::Free => None,
        }
    }

    fn object_stream(&self, xref: &Xref, number: u32) -> Result<Arc<ObjectStream>> {
        if let Some(stream) = self.object_streams.read().unwrap_or_else(PoisonError::into_inner).streams.get(&number) {
            return Ok(Arc::clone(stream));
        }
        let Some(XrefEntry::InFile(entry)) = xref.entries.get(&number) else {
            return Err(Error::Xref(XrefError::ObjectStreamMissing(number)));
        };
        let indirect = self.reader().read_indirect(entry.offset, &|id| self.load_direct_length(xref, id))?;
        let object = self.decrypted(indirect.id, indirect.object)?;
        let stream = Arc::new(ObjectStream::parse(object.as_stream()?, &self.limits)?);
        let budget = usize::try_from(self.limits.max_cached_object_stream_bytes).unwrap_or(usize::MAX);
        let mut cache = self.object_streams.write().unwrap_or_else(PoisonError::into_inner);
        // Past the budget the streams are all forgotten, not kept from
        // being read: each holds its whole decoded data.
        if cache.bytes + stream.len() > budget {
            cache.bytes = 0;
            cache.streams.clear();
        }
        cache.bytes += stream.len();
        cache.streams.insert(number, Arc::clone(&stream));
        Ok(stream)
    }

    fn decrypted(&self, id: ObjectId, object: Object) -> Result<Object> {
        match &self.cipher {
            Some(cipher) if Some(id.number) != self.encrypt_number => cipher.decrypt_object(id, object),
            Some(_) | None => Ok(object),
        }
    }

    /// The cross-reference data rebuilt by scanning, done once on first need.
    fn rebuilt_xref(&self) -> Option<&Xref> {
        self.rebuilt
            .get_or_init(|| {
                let rebuilt = rebuild_xref(&self.reader()).ok()?;
                self.diagnostics.report(Warning::RebuiltXref("an object was not at its offset".to_owned())).ok()?;
                Some(rebuilt)
            })
            .as_ref()
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store").field("xref", &self.xref).field("changes", &self.changes.len()).finish_non_exhaustive()
    }
}

// ========================================================================
// Resolved
// ========================================================================

impl Deref for Resolved<'_> {
    type Target = Object;

    fn deref(&self) -> &Object {
        match self {
            Self::Direct(object) => object,
            Self::Indirect(object) => object,
        }
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::internal::core::write::{SaveMode, SaveOptions, save};

    #[test]
    fn test_derived_value_is_made_once_until_an_edit() {
        let mut store = Store::new(Limits::default());
        let id = store.insert(Object::Integer(7));
        let made = Cell::new(0);
        let derive = || {
            made.set(made.get() + 1);
            Ok(made.get())
        };
        assert_eq!(*store.derived(id, derive).unwrap(), 1);
        assert_eq!(*store.derived(id, derive).unwrap(), 1);
        // Another type from the same object is its own value.
        assert_eq!(*store.derived(id, || Ok("text")).unwrap(), "text");
        store.update(id, Object::Integer(8));
        assert_eq!(*store.derived(id, derive).unwrap(), 2);
    }

    #[test]
    fn test_derived_cache_keeps_serving_after_it_fills() {
        let mut store = Store::new(Limits::default());
        let ids: Vec<ObjectId> = (0..=MAX_DERIVED).map(|_| store.insert(Object::Null)).collect();
        let made = Cell::new(0);
        let derive = || {
            made.set(made.get() + 1);
            Ok(())
        };
        for &id in &ids {
            store.derived(id, derive).unwrap();
        }
        assert_eq!(made.get(), MAX_DERIVED + 1);
        // The newest value was kept when the cache was cleared, so it is
        // not made again; the oldest was forgotten, so it is.
        store.derived(ids[MAX_DERIVED], derive).unwrap();
        assert_eq!(made.get(), MAX_DERIVED + 1);
        store.derived(ids[0], derive).unwrap();
        assert_eq!(made.get(), MAX_DERIVED + 2);
    }

    #[test]
    fn test_weighed_values_stay_within_their_budget() {
        let mut store = Store::new(Limits::default());
        let ids: Vec<ObjectId> = (0..4).map(|_| store.insert(Object::Null)).collect();
        let made = Cell::new(0);
        let ask = |id: ObjectId, bytes: u64| {
            store.derived_within(id, 10, |_: &u8| bytes, || Ok(made.replace(made.get() + 1))).unwrap();
        };
        let bytes = || store.derived.read().unwrap().bytes;
        store.derived(ids[0], || Ok("counted")).unwrap();
        ask(ids[0], 6);
        ask(ids[0], 6);
        assert_eq!((made.get(), bytes()), (1, 6));
        // Over the budget, the weighed ones go and the newest stays.
        ask(ids[1], 5);
        ask(ids[1], 5);
        assert_eq!((made.get(), bytes()), (2, 5));
        // One too large to keep leaves the others kept.
        ask(ids[2], 11);
        ask(ids[2], 11);
        ask(ids[1], 5);
        assert_eq!((made.get(), bytes()), (4, 5));
        // A value only counted is not cleared for the budget.
        assert_eq!(*store.derived(ids[0], || Ok("made again")).unwrap(), "counted");
    }

    /// A saved file of twenty pages, whose ids are returned.
    fn twenty_pages(object_streams: bool) -> (Bytes, Vec<ObjectId>) {
        let mut built = Store::new(Limits::default());
        let root = built.catalog().unwrap().as_dict().unwrap().get(b"Pages").and_then(Object::as_reference).unwrap();
        let ids: Vec<ObjectId> = (0..20)
            .map(|_| {
                built.insert(Object::Dictionary(Dictionary::from_iter([(
                    Name::from(b"Type"),
                    Object::Name(Name::from(b"Page")),
                )])))
            })
            .collect();
        built.update(
            root,
            Object::Dictionary(Dictionary::from_iter([
                (Name::from(b"Type"), Object::Name(Name::from(b"Pages"))),
                (Name::from(b"Kids"), Object::Array(ids.iter().copied().map(Object::Reference).collect())),
                (Name::from(b"Count"), Object::Integer(20)),
            ])),
        );
        let options = SaveOptions { object_streams, ..SaveOptions::default() };
        (Bytes::from(save(&built, SaveMode::FullRewrite, &options).unwrap()), ids)
    }

    #[test]
    fn test_object_cache_is_cleared_at_its_cap() {
        let (file, ids) = twenty_pages(false);
        let limits = Limits { max_cached_objects: 10, ..Limits::default() };
        let store = Store::open(file, OpenOptions { limits, ..OpenOptions::default() }).unwrap();
        for &id in &ids {
            assert!(store.get(id).unwrap().as_dict().is_ok());
        }
        let kept = store.loaded.read().unwrap().len();
        assert!((1..=10).contains(&kept), "{kept} objects kept");
    }

    #[test]
    fn test_object_stream_cache_is_cleared_at_its_budget() {
        let (file, ids) = twenty_pages(true);
        let limits = Limits { max_cached_object_stream_bytes: 1, ..Limits::default() };
        let store = Store::open(file, OpenOptions { limits, ..OpenOptions::default() }).unwrap();
        for &id in &ids {
            assert!(store.get(id).unwrap().as_dict().is_ok());
        }
        let cache = store.object_streams.read().unwrap();
        assert_eq!(cache.streams.len(), 1, "one stream at a time fits a budget of one byte");
    }
}
