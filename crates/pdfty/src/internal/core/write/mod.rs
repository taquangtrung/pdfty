//! Saving: full rewrites and incremental updates.
//!
//! A full rewrite writes every object reachable from the trailer, numbered
//! afresh from 1, optionally packing objects into object streams and
//! compressing streams that have no filter. Page tree counts are corrected
//! to the pages the file actually holds. Stream data is copied as stored,
//! never decoded. An incremental update appends only the changed objects and
//! a new cross-reference section, so the original bytes stay a prefix of the
//! saved file and signatures over them stay valid. An incremental update of
//! an encrypted file keeps its `/Encrypt` dictionary and encrypts what it
//! adds with the file's own key.

mod page_tree;
mod serialize;
mod xref;

use std::collections::{HashMap, HashSet, VecDeque};

use miniz_oxide::deflate::compress_to_vec_zlib;

use crate::internal::core::crypt::{ObjectCipher, new_file_id};
use crate::internal::core::error::{EncryptionError, Error, Result, Warning, XrefError};
use crate::internal::core::store::{Change, Store};
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString, Stream, StringFormat};
use crate::internal::core::write::page_tree::page_tree_fixes;
use crate::internal::core::write::serialize::{write_indirect, write_indirect_renumbered};
use crate::internal::core::write::xref::{XrefStyle, XrefWriter};

pub use crate::internal::core::write::serialize::write_object;

// ========================================================================
// Constants
// ========================================================================

const BINARY_COMMENT: &[u8] = b"%\xE2\xE3\xCF\xD3\n";
const AES_128_VERSION: &[u8] = b"1.6";
const AES_256_VERSION: &[u8] = b"1.7";
const DEFAULT_VERSION: &[u8] = b"1.7";
const FLATE_LEVEL: u8 = 6;
const HEADER_PREFIX: &[u8] = b"%PDF-";
const HEADER_WINDOW: usize = 1024;
const MAX_OBJECTS_PER_STREAM: usize = 100;
/// Streams shorter than this are not worth compressing.
const MIN_COMPRESS_LEN: usize = 64;
const OBJECT_STREAM_VERSION: &[u8] = b"1.5";
const PERMISSION_ACCESSIBILITY: u32 = 1 << 9;
const PERMISSION_ANNOTATE: u32 = 1 << 5;
const PERMISSION_ASSEMBLE: u32 = 1 << 10;
const PERMISSION_COPY: u32 = 1 << 4;
const PERMISSION_FILL_FORMS: u32 = 1 << 8;
const PERMISSION_MODIFY: u32 = 1 << 3;
const PERMISSION_PRINT: u32 = 1 << 2;
const PERMISSION_PRINT_HIGH_QUALITY: u32 = 1 << 11;
/// Bits 7, 8 and 13 to 32, which must be set.
const PERMISSION_RESERVED: u32 = 0xFFFF_F0C0;
const SIGNATURES_EXIST_FLAG: i64 = 1;
const VERSION_LEN: usize = 3;

// ========================================================================
// Data Structures
// ========================================================================

/// How to save: start from [`SaveOptions::default`] and change what
/// matters, by field or with the `with_` methods.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct SaveOptions {
    /// Allow a full rewrite of a signed file, which invalidates its signatures.
    pub allow_invalidating_signatures: bool,
    /// In a full rewrite, Flate-compress streams that have no filter.
    pub compress_streams: bool,
    /// In a full rewrite, encrypt the output with the standard (password)
    /// security handler; without it, the output is not encrypted, even if
    /// the input was. An incremental update cannot change a file's
    /// encryption: it keeps it, and encrypts what it adds with the file's
    /// key.
    pub encryption: Option<Encryption>,
    /// In a full rewrite, pack objects into object streams with a
    /// cross-reference stream (PDF 1.5).
    pub object_streams: bool,
}

/// Password encryption of a saved file, made with [`Encryption::new`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Encryption {
    /// The cipher.
    pub algorithm: EncryptionAlgorithm,
    /// Opens the file with every permission. Empty means the user password.
    pub owner_password: Vec<u8>,
    /// What a reader that opens the file with the user password may do.
    pub permissions: Permissions,
    /// Opens the file with [`Encryption::permissions`]. May be empty, so
    /// the file opens without a password but keeps its permissions.
    pub user_password: Vec<u8>,
}

/// The cipher of an encrypted file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncryptionAlgorithm {
    /// AES-128, revision 4 (PDF 1.6), for old readers.
    Aes128,
    /// AES-256, revision 6 (PDF 2.0, readable by PDF 1.7 readers).
    #[default]
    Aes256,
}

/// What a reader that opens a file with the user password may do. Readers
/// enforce these; the encryption does not.
#[expect(clippy::struct_excessive_bools, reason = "one flag per permission bit of ISO 32000")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    /// Add or change annotations and fill in forms (bit 6).
    pub annotate: bool,
    /// Insert, rotate or delete pages and change bookmarks (bit 11).
    pub assemble: bool,
    /// Copy or extract text and graphics (bit 5).
    pub copy: bool,
    /// Extract text and graphics for accessibility (bit 10).
    pub extract_for_accessibility: bool,
    /// Fill in form fields, even without `annotate` (bit 9).
    pub fill_forms: bool,
    /// Change the document in other ways (bit 4).
    pub modify: bool,
    /// Print (bit 3).
    pub print: bool,
    /// Print at full quality rather than a low-resolution image (bit 12).
    pub print_high_quality: bool,
}

/// The encryption of one full rewrite.
struct SaveEncryption {
    cipher: ObjectCipher,
    /// The `/Encrypt` dictionary, written unencrypted.
    dict: Dictionary,
    /// The trailer's `/ID`, whose first string the keys depend on.
    file_id: Object,
}

/// An object waiting to be packed into an object stream.
struct PackedObject {
    number: u32,
    object: Object,
}

/// Whether to rewrite the file or append to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveMode {
    /// Write every reachable object afresh.
    FullRewrite,
    /// Append the changed objects to the original bytes.
    Incremental,
}

// ========================================================================
// Encryption
// ========================================================================

impl Encryption {
    /// Encryption with `algorithm` and every permission, opened by either
    /// password; an empty owner password means the user password.
    #[must_use]
    pub fn new(algorithm: EncryptionAlgorithm, user_password: Vec<u8>, owner_password: Vec<u8>) -> Self {
        Self { algorithm, owner_password, permissions: Permissions::default(), user_password }
    }

    setters! {
        /// Sets [`Self::permissions`].
        with_permissions: permissions: Permissions;
    }
}

// ========================================================================
// Permissions
// ========================================================================

impl Default for Permissions {
    /// Every permission.
    fn default() -> Self {
        Self {
            annotate: true,
            assemble: true,
            copy: true,
            extract_for_accessibility: true,
            fill_forms: true,
            modify: true,
            print: true,
            print_high_quality: true,
        }
    }
}

impl Permissions {
    /// The `/P` value: the granted bits, with the reserved bits 7, 8 and 13
    /// to 32 set and bits 1 and 2 clear.
    #[must_use]
    pub fn to_p(self) -> i32 {
        let granted = [
            (self.print, PERMISSION_PRINT),
            (self.modify, PERMISSION_MODIFY),
            (self.copy, PERMISSION_COPY),
            (self.annotate, PERMISSION_ANNOTATE),
            (self.fill_forms, PERMISSION_FILL_FORMS),
            (self.extract_for_accessibility, PERMISSION_ACCESSIBILITY),
            (self.assemble, PERMISSION_ASSEMBLE),
            (self.print_high_quality, PERMISSION_PRINT_HIGH_QUALITY),
        ];
        let bits =
            granted.iter().filter(|(allowed, _)| *allowed).fold(PERMISSION_RESERVED, |bits, (_, bit)| bits | bit);
        i32::from_le_bytes(bits.to_le_bytes())
    }
}

// ========================================================================
// SaveOptions
// ========================================================================

impl SaveOptions {
    setters! {
        /// Sets [`Self::allow_invalidating_signatures`].
        with_allow_invalidating_signatures: allow_invalidating_signatures: bool;
        /// Sets [`Self::compress_streams`].
        with_compress_streams: compress_streams: bool;
        /// Sets [`Self::encryption`].
        with_encryption: encryption: Option<Encryption>;
        /// Sets [`Self::object_streams`].
        with_object_streams: object_streams: bool;
    }
}

// ========================================================================
// Saving
// ========================================================================

/// Saves the document.
///
/// An incremental save of a file whose cross-reference data was rebuilt
/// would point back at the broken data, so it becomes a full rewrite with a
/// warning; if the file is signed, that fails unless
/// [`SaveOptions::allow_invalidating_signatures`] is set. An incremental
/// save cannot change a file's encryption, so [`SaveOptions::encryption`]
/// with one of an intact file is an error; an encrypted file keeps its
/// encryption, and what the update adds is encrypted with its key.
pub fn save(store: &Store, mode: SaveMode, options: &SaveOptions) -> Result<Vec<u8>> {
    match mode {
        SaveMode::Incremental if options.encryption.is_some() && !store.is_repaired() => {
            Err(Error::Encryption(EncryptionError::NeedsFullRewrite))
        }
        SaveMode::Incremental if store.is_repaired() => {
            store.report(Warning::RewroteRepairedFile)?;
            save_full(store, options)
        }
        SaveMode::Incremental => save_incremental(store),
        SaveMode::FullRewrite => save_full(store, options),
    }
}

fn is_signed(store: &Store) -> Result<bool> {
    let catalog = store.catalog()?;
    let Some(form) = store.get_key(catalog.as_dict()?, b"AcroForm")? else { return Ok(false) };
    let Ok(form) = form.as_dict() else { return Ok(false) };
    let flags = store.get_key(form, b"SigFlags")?.and_then(|flags| flags.as_integer().ok()).unwrap_or(0);
    Ok(flags & SIGNATURES_EXIST_FLAG != 0)
}

/// The version in the file's header, or 1.7.
fn header_version(store: &Store) -> Result<Vec<u8>> {
    let head = store.source().read_at(0, HEADER_WINDOW)?;
    let version = head
        .windows(HEADER_PREFIX.len())
        .position(|window| window == HEADER_PREFIX)
        .and_then(|at| head.get(at + HEADER_PREFIX.len()..at + HEADER_PREFIX.len() + VERSION_LEN))
        .filter(|version| version[0].is_ascii_digit() && version[1] == b'.' && version[2].is_ascii_digit());
    Ok(version.unwrap_or(DEFAULT_VERSION).to_vec())
}

// ========================================================================
// Full rewrite
// ========================================================================

/// A full rewrite of an encrypted file writes it decrypted: objects come
/// from the store already decrypted, and `/Encrypt` is not copied.
fn save_full(store: &Store, options: &SaveOptions) -> Result<Vec<u8>> {
    if is_signed(store)? && !options.allow_invalidating_signatures {
        return Err(Error::WouldInvalidateSignatures);
    }
    let order = reachable_objects(store)?;
    let page_tree = page_tree_fixes(store)?;
    let renumber: HashMap<u32, u32> =
        order.iter().enumerate().map(|(index, id)| (id.number, u32::try_from(index + 1).unwrap_or(u32::MAX))).collect();
    let mut version = header_version(store)?;
    let mut minimum_versions = vec![];
    if options.object_streams {
        minimum_versions.push(OBJECT_STREAM_VERSION);
    }
    let encryption = match &options.encryption {
        Some(encryption) => {
            minimum_versions.push(match encryption.algorithm {
                EncryptionAlgorithm::Aes128 => AES_128_VERSION,
                EncryptionAlgorithm::Aes256 => AES_256_VERSION,
            });
            Some(SaveEncryption::new(store, encryption)?)
        }
        None => None,
    };
    for minimum in minimum_versions {
        if version.as_slice() < minimum {
            version = minimum.to_vec();
        }
    }
    let cipher = encryption.as_ref().map(|encryption| &encryption.cipher);
    let renumber_id = |id: ObjectId| renumber.get(&id.number).map(|&number| ObjectId::new(number, 0));
    // The output is rarely much larger than the input.
    let mut out = Vec::with_capacity(usize::try_from(store.source().size()).unwrap_or(0));
    out.extend_from_slice(HEADER_PREFIX);
    out.extend_from_slice(&version);
    out.push(b'\n');
    out.extend_from_slice(BINARY_COMMENT);

    let mut xref = XrefWriter::default();
    let mut packed = Vec::new();
    for id in &order {
        store.limits().check_cancelled()?;
        let loaded = store.get(*id)?;
        let source = page_tree.get(&id.number).unwrap_or(&loaded);
        let number = renumber[&id.number];
        let is_stream = matches!(source, Object::Stream(_));
        let new_id = ObjectId::new(number, 0);
        if options.object_streams && !is_stream {
            // Objects in an object stream are encrypted with the stream.
            packed.push(PackedObject { number, object: renumbered(source, &renumber) });
        } else if cipher.is_none() && !(options.compress_streams && is_stream) {
            // Unchanged apart from numbering, so written without a copy.
            xref.add_in_file(number, 0, out.len() as u64);
            write_indirect_renumbered(&mut out, new_id, source, &renumber_id)?;
        } else {
            let mut object = renumbered(source, &renumber);
            if options.compress_streams {
                compress_if_unfiltered(&mut object);
            }
            if let Some(cipher) = cipher {
                object = cipher.encrypt_object(new_id, object)?;
            }
            xref.add_in_file(number, 0, out.len() as u64);
            write_indirect(&mut out, new_id, &object)?;
        }
    }
    let mut next_number = u32::try_from(order.len() + 1).unwrap_or(u32::MAX);
    for chunk in packed.chunks(MAX_OBJECTS_PER_STREAM) {
        let id = ObjectId::new(next_number, 0);
        next_number += 1;
        let mut stream = Object::Stream(object_stream(chunk, &mut xref, id.number)?);
        if let Some(cipher) = cipher {
            stream = cipher.encrypt_object(id, stream)?;
        }
        xref.add_in_file(id.number, 0, out.len() as u64);
        write_indirect(&mut out, id, &stream)?;
    }

    let mut trailer = Dictionary::new();
    for key in [b"Root".as_slice(), b"Info", b"ID"] {
        if let Some(value) = store.trailer().get(key) {
            trailer.insert(key, renumbered(value, &renumber));
        }
    }
    if let Some(encryption) = encryption {
        let id = ObjectId::new(next_number, 0);
        next_number += 1;
        xref.add_in_file(id.number, 0, out.len() as u64);
        write_indirect(&mut out, id, &Object::Dictionary(encryption.dict))?;
        trailer.insert(b"Encrypt", Object::Reference(id));
        trailer.insert(b"ID", encryption.file_id);
    }
    let style = if options.object_streams { XrefStyle::Stream } else { XrefStyle::Table };
    xref.finish(&mut out, style, trailer, next_number, None)?;
    Ok(out)
}

impl SaveEncryption {
    /// Keeps the file's `/ID`, or makes one if it has none.
    fn new(store: &Store, encryption: &Encryption) -> Result<Self> {
        let existing = store.trailer().get(b"ID").and_then(|id| id.as_array().ok()).and_then(|id| {
            let Object::String(first) = id.first()? else { return None };
            Some((first.bytes.to_vec(), Object::Array(id.to_vec())))
        });
        let (first, file_id) = if let Some(existing) = existing {
            existing
        } else {
            let id = new_file_id()?;
            let string = Object::String(PdfString { bytes: id.clone().into(), format: StringFormat::Hexadecimal });
            (id, Object::Array(vec![string.clone(), string]))
        };
        let (cipher, dict) = ObjectCipher::for_encryption(encryption, &first)?;
        Ok(Self { cipher, dict, file_id })
    }
}

/// Every object reachable from the trailer, in the order first reached.
fn reachable_objects(store: &Store) -> Result<Vec<ObjectId>> {
    let mut order = Vec::new();
    let mut seen = HashSet::new();
    let mut queue: VecDeque<ObjectId> = VecDeque::new();
    for key in [b"Root".as_slice(), b"Info"] {
        if let Some(id) = store.trailer().get(key).and_then(Object::as_reference) {
            queue.push_back(id);
        }
    }
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id.number) {
            continue;
        }
        store.limits().check_cancelled()?;
        let object = store.get(id)?;
        order.push(id);
        collect_references(&object, &mut |reference| queue.push_back(reference));
    }
    Ok(order)
}

fn collect_references(object: &Object, found: &mut impl FnMut(ObjectId)) {
    match object {
        Object::Array(items) => items.iter().for_each(|item| collect_references(item, found)),
        Object::Dictionary(dict) => dict.iter().for_each(|(_, value)| collect_references(value, found)),
        Object::Reference(id) => found(*id),
        Object::Stream(stream) => stream.dict.iter().for_each(|(_, value)| collect_references(value, found)),
        Object::Boolean(_)
        | Object::Integer(_)
        | Object::Name(_)
        | Object::Null
        | Object::Real(_)
        | Object::String(_) => {}
    }
}

/// A copy of `object` with references renumbered; a reference to an object
/// that was not reached becomes null.
fn renumbered(object: &Object, renumber: &HashMap<u32, u32>) -> Object {
    match object {
        Object::Array(items) => Object::Array(items.iter().map(|item| renumbered(item, renumber)).collect()),
        Object::Dictionary(dict) => Object::Dictionary(renumbered_dict(dict, renumber)),
        Object::Reference(id) => {
            renumber.get(&id.number).map_or(Object::Null, |&number| Object::Reference(ObjectId::new(number, 0)))
        }
        Object::Stream(stream) => {
            Object::Stream(Stream { data: stream.data.clone(), dict: renumbered_dict(&stream.dict, renumber) })
        }
        Object::Boolean(_)
        | Object::Integer(_)
        | Object::Name(_)
        | Object::Null
        | Object::Real(_)
        | Object::String(_) => object.clone(),
    }
}

fn renumbered_dict(dict: &Dictionary, renumber: &HashMap<u32, u32>) -> Dictionary {
    dict.iter().map(|(key, value)| (key.clone(), renumbered(value, renumber))).collect()
}

fn compress_if_unfiltered(object: &mut Object) {
    let Object::Stream(stream) = object else { return };
    if stream.dict.get(b"Filter").is_some() || stream.data.len() < MIN_COMPRESS_LEN {
        return;
    }
    let packed = compress_to_vec_zlib(&stream.data, FLATE_LEVEL);
    if packed.len() < stream.data.len() {
        stream.dict.insert(b"Filter", Name::from(b"FlateDecode"));
        stream.dict.remove(b"DecodeParms");
        *stream = Stream::new(stream.dict.clone(), packed);
    }
}

/// Packs `objects` into one compressed object stream numbered `number`.
fn object_stream(objects: &[PackedObject], xref: &mut XrefWriter, number: u32) -> Result<Stream> {
    let mut header = Vec::new();
    let mut body = Vec::new();
    for (index, member) in objects.iter().enumerate() {
        header.extend(format!("{} {} ", member.number, body.len()).bytes());
        write_object(&mut body, &member.object)?;
        body.push(b'\n');
        xref.add_compressed(member.number, number, u32::try_from(index).unwrap_or(u32::MAX));
    }
    let mut dict = Dictionary::new();
    dict.insert(b"Type", Name::from(b"ObjStm"));
    dict.insert(b"N", i64::try_from(objects.len()).unwrap_or(i64::MAX));
    dict.insert(b"First", i64::try_from(header.len()).unwrap_or(i64::MAX));
    dict.insert(b"Filter", Name::from(b"FlateDecode"));
    header.extend_from_slice(&body);
    Ok(Stream::new(dict, compress_to_vec_zlib(&header, FLATE_LEVEL)))
}

// ========================================================================
// Incremental update
// ========================================================================

fn save_incremental(store: &Store) -> Result<Vec<u8>> {
    let size = usize::try_from(store.source().size()).unwrap_or(usize::MAX);
    let mut out = store.source().read_at(0, size)?.to_vec();
    if store.changes().is_empty() && !store.trailer_changed() {
        return Ok(out);
    }
    let startxref = store.xref().startxref.ok_or(Error::Xref(XrefError::NoStartxref))?;
    if !out.ends_with(b"\n") && !out.ends_with(b"\r") {
        out.push(b'\n');
    }
    let mut xref = XrefWriter::default();
    let mut next_number = store.next_number();
    for (&number, change) in store.changes() {
        store.limits().check_cancelled()?;
        let generation = store.generation_of(number);
        match change {
            Change::Updated(object) => {
                let id = ObjectId::new(number, generation);
                // What the update adds is encrypted with the file's key; the
                // `/Encrypt` object itself is never encrypted.
                let encrypted = match store.cipher() {
                    Some(cipher) if store.encrypt_number() != Some(number) => {
                        Some(cipher.encrypt_object(id, object.as_ref().clone())?)
                    }
                    Some(_) | None => None,
                };
                xref.add_in_file(number, generation, out.len() as u64);
                write_indirect(&mut out, id, encrypted.as_ref().unwrap_or(object))?;
            }
            Change::Deleted => xref.add_free(number, generation.saturating_add(1)),
        }
    }
    let old_size = store.trailer().get(b"Size").and_then(|size| size.as_integer().ok()).unwrap_or(0);
    next_number = next_number.max(u32::try_from(old_size).unwrap_or(0));
    let mut trailer: Dictionary = store.trailer().clone();
    trailer.remove(b"Size");
    let style = if store.xref_is_stream()? { XrefStyle::Stream } else { XrefStyle::Table };
    xref.finish(&mut out, style, trailer, next_number, Some(startxref))?;
    Ok(out)
}
