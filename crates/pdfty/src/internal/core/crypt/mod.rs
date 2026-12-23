//! Encryption and decryption, and the security handlers that find a
//! file's key.
//!
//! A security handler only turns credentials into the file key: the
//! standard handler from a password, the public-key handler from a
//! certificate. Strings and stream data are then decrypted as objects are
//! loaded, and encrypted as they are saved, with a key derived per object
//! (RC4 and AES-128) or the file key itself (AES-256), whichever handler
//! found it.

mod cipher;
mod standard;

use std::fmt;
use std::sync::Arc;

use bytes::Bytes;

use crate::internal::core::crypt::cipher::{aes_decrypt, aes_encrypt, md5, random_bytes, rc4};
use crate::internal::core::crypt::standard::{NewHandler, StandardParams};
use crate::internal::core::error::{EncryptionError, Error, Result};
use crate::internal::core::syntax::{Dictionary, Name, Object, ObjectId, PdfString, Stream, StringFormat};
use crate::internal::core::write::{Encryption, EncryptionAlgorithm};

// ========================================================================
// Constants
// ========================================================================

const AES_128_KEY_BITS: i64 = 128;
const AES_256_KEY_BITS: i64 = 256;
const AES_SALT: &[u8] = b"sAlT";
const BITS_PER_BYTE: i64 = 8;
const FILE_ID_LEN: usize = 16;
/// The name of the one crypt filter an encrypted file is written with.
const CRYPT_FILTER: &[u8] = b"StdCF";
const MAX_OBJECT_KEY: usize = 16;
const OBJECT_KEY_EXTRA: usize = 5;
const VERSION_AES_256: i64 = 5;
const VERSION_CRYPT_FILTERS: i64 = 4;

/// The `/Filter` of the standard (password) security handler.
const STANDARD_FILTER: &[u8] = b"Standard";

// ========================================================================
// Data Structures
// ========================================================================

/// The standard (password) security handler, which opens a file with its
/// user or owner password.
#[derive(Clone, Debug, Default)]
pub struct StandardHandler {
    password: Vec<u8>,
}

/// Decrypts and encrypts the strings and streams of one file, object by
/// object, with its file key: a reader decrypts as objects are loaded, and
/// an incremental update encrypts what it adds, so the file keeps its one
/// key and its `/Encrypt` dictionary.
#[derive(Clone, Debug)]
pub(crate) struct ObjectCipher {
    encrypt_metadata: bool,
    key: Vec<u8>,
    stream_method: Method,
    string_method: Method,
}

/// How data is encrypted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    /// AES-128 with a key per object.
    Aes128,
    /// AES-256 with the file key.
    Aes256,
    /// Not encrypted.
    Identity,
    /// RC4 with a key per object.
    Rc4,
}

// ========================================================================
// Traits
// ========================================================================

/// Finds the key of a file encrypted by one security handler, from the
/// credentials it was made with.
///
/// The standard handler is built in; another, such as the public-key
/// handler, is given to [`OpenOptions`](crate::internal::core::store::OpenOptions) and chosen by
/// the `/Filter` of the file's `/Encrypt` dictionary.
pub trait SecurityHandler: fmt::Debug + Send + Sync {
    /// The `/Filter` name of the handler, as `Standard`.
    fn filter(&self) -> &[u8];

    /// The file key, from the `/Encrypt` dictionary and the first string
    /// of the trailer's `/ID`; `None` when the credentials do not open it.
    fn file_key(&self, encrypt: &Dictionary, id: &[u8]) -> Result<Option<Vec<u8>>>;
}

// ========================================================================
// ObjectCipher
// ========================================================================

impl ObjectCipher {
    /// Sets up the cipher of an open file from its resolved `/Encrypt`
    /// dictionary and the first string of the trailer's `/ID`, with the one
    /// of `handlers` whose filter the dictionary names.
    pub(crate) fn new(encrypt: &Dictionary, id: &[u8], handlers: &[Arc<dyn SecurityHandler>]) -> Result<Self> {
        let filter = encrypt.get(b"Filter").and_then(|value| value.as_name().ok());
        let Some(handler) = handlers.iter().find(|handler| Some(handler.filter()) == filter) else {
            let name = filter.map_or_else(|| "none".to_owned(), |name| String::from_utf8_lossy(name).into_owned());
            return Err(Error::Encryption(EncryptionError::UnsupportedHandler(name)));
        };
        let key = handler.file_key(encrypt, id)?.ok_or(Error::Encryption(EncryptionError::WrongPassword))?;
        let version = encrypt.get(b"V").and_then(|value| value.as_integer().ok()).unwrap_or(0);
        let (string_method, stream_method) = if version >= VERSION_CRYPT_FILTERS {
            (crypt_filter_method(encrypt, b"StrF")?, crypt_filter_method(encrypt, b"StmF")?)
        } else {
            (Method::Rc4, Method::Rc4)
        };
        let encrypt_metadata = !matches!(encrypt.get(b"EncryptMetadata"), Some(Object::Boolean(false)));
        Ok(Self { encrypt_metadata, key, stream_method, string_method })
    }

    /// Decrypts every string and stream in `object`, which is object `id`.
    pub(crate) fn decrypt_object(&self, id: ObjectId, object: Object) -> Result<Object> {
        match object {
            Object::Stream(stream) => self.decrypt_stream(id, stream).map(Object::Stream),
            other => self.decrypt_strings(id, other),
        }
    }

    fn decrypt_strings(&self, id: ObjectId, object: Object) -> Result<Object> {
        map_strings(object, &|bytes| self.decrypt_bytes(id, self.string_method, bytes))
    }

    fn decrypt_stream(&self, id: ObjectId, stream: Stream) -> Result<Stream> {
        let dict = map_dict_strings(&stream.dict, &|bytes| self.decrypt_bytes(id, self.string_method, bytes))?;
        let skip = dict.has_type(b"XRef")
            || (dict.has_type(b"Metadata") && !self.encrypt_metadata)
            || uses_identity_crypt_filter(&dict);
        let data =
            if skip { stream.data } else { Bytes::from(self.decrypt_bytes(id, self.stream_method, &stream.data)?) };
        Ok(Stream { data, dict })
    }

    fn decrypt_bytes(&self, id: ObjectId, method: Method, data: &[u8]) -> Result<Vec<u8>> {
        match method {
            Method::Identity => Ok(data.to_vec()),
            Method::Aes256 => aes_decrypt(&self.key, data),
            Method::Aes128 => aes_decrypt(&self.object_key(id, true), data),
            Method::Rc4 => rc4(&self.object_key(id, false), data),
        }
    }

    fn object_key(&self, id: ObjectId, aes: bool) -> Vec<u8> {
        object_key(&self.key, id, aes)
    }

    /// Sets up the cipher of a file saved with `encryption`, whose `/ID`
    /// will start with `id`, and returns the `/Encrypt` dictionary to
    /// write, which itself must not be encrypted.
    pub(crate) fn for_encryption(encryption: &Encryption, id: &[u8]) -> Result<(Self, Dictionary)> {
        let user = &encryption.user_password;
        let owner = &encryption.owner_password;
        let permissions = encryption.permissions.to_p();
        let (handler, version, key_bits, cfm, method) = match encryption.algorithm {
            EncryptionAlgorithm::Aes128 => (
                StandardParams::create_aes_128(user, owner, permissions, id)?,
                VERSION_CRYPT_FILTERS,
                AES_128_KEY_BITS,
                b"AESV2".as_slice(),
                Method::Aes128,
            ),
            EncryptionAlgorithm::Aes256 => (
                StandardParams::create_aes_256(user, owner, permissions, id)?,
                VERSION_AES_256,
                AES_256_KEY_BITS,
                b"AESV3".as_slice(),
                Method::Aes256,
            ),
        };
        let NewHandler { file_key, params, perms } = handler;
        let filter = Dictionary::from_iter([
            (Name::from(b"AuthEvent"), Object::Name(Name::from(b"DocOpen"))),
            (Name::from(b"CFM"), Object::Name(Name::from(cfm))),
            (Name::from(b"Length"), Object::Integer(key_bits / BITS_PER_BYTE)),
        ]);
        let mut dict = Dictionary::from_iter([
            (Name::from(b"Filter"), Object::Name(Name::from(b"Standard"))),
            (Name::from(b"V"), Object::Integer(version)),
            (Name::from(b"R"), Object::Integer(params.revision)),
            (Name::from(b"Length"), Object::Integer(key_bits)),
            (Name::from(b"CF"), Object::Dictionary(Dictionary::from_iter([(Name::from(CRYPT_FILTER), filter.into())]))),
            (Name::from(b"StmF"), Object::Name(Name::from(CRYPT_FILTER))),
            (Name::from(b"StrF"), Object::Name(Name::from(CRYPT_FILTER))),
            (Name::from(b"O"), hex_string(params.owner)),
            (Name::from(b"U"), hex_string(params.user)),
            (Name::from(b"P"), Object::Integer(i64::from(params.permissions))),
        ]);
        if encryption.algorithm == EncryptionAlgorithm::Aes256 {
            dict.insert(b"OE", hex_string(params.owner_key));
            dict.insert(b"UE", hex_string(params.user_key));
            dict.insert(b"Perms", hex_string(perms));
        }
        Ok((Self { encrypt_metadata: true, key: file_key, stream_method: method, string_method: method }, dict))
    }

    /// Encrypts every string and stream in `object`, which is saved as
    /// object `id`: the reverse of [`Self::decrypt_object`], which skips
    /// what it skips.
    pub(crate) fn encrypt_object(&self, id: ObjectId, object: Object) -> Result<Object> {
        let encrypt = |bytes: &[u8]| self.encrypt_bytes(id, self.string_method, bytes);
        match object {
            Object::Stream(stream) => {
                let dict = map_dict_strings(&stream.dict, &encrypt)?;
                let skip = dict.has_type(b"XRef")
                    || (dict.has_type(b"Metadata") && !self.encrypt_metadata)
                    || uses_identity_crypt_filter(&dict);
                let data = if skip {
                    stream.data
                } else {
                    Bytes::from(self.encrypt_bytes(id, self.stream_method, &stream.data)?)
                };
                Ok(Object::Stream(Stream { data, dict }))
            }
            other => map_strings(other, &encrypt),
        }
    }

    fn encrypt_bytes(&self, id: ObjectId, method: Method, data: &[u8]) -> Result<Vec<u8>> {
        match method {
            Method::Identity => Ok(data.to_vec()),
            Method::Aes256 => aes_encrypt(&self.key, data),
            Method::Aes128 => aes_encrypt(&self.object_key(id, true), data),
            Method::Rc4 => rc4(&self.object_key(id, false), data),
        }
    }
}

// ========================================================================
// StandardHandler
// ========================================================================

impl StandardHandler {
    /// The handler that tries `password` as the user, then the owner
    /// password; the empty password opens most files that have one.
    #[must_use]
    pub fn new(password: Vec<u8>) -> Self {
        Self { password }
    }
}

impl SecurityHandler for StandardHandler {
    fn filter(&self) -> &[u8] {
        STANDARD_FILTER
    }

    fn file_key(&self, encrypt: &Dictionary, id: &[u8]) -> Result<Option<Vec<u8>>> {
        StandardParams::from_dict(encrypt, id)?.file_key(&self.password)
    }
}

// ========================================================================
// Helpers
// ========================================================================

/// A new random file identifier, for a file that has no `/ID`.
pub(crate) fn new_file_id() -> Result<Vec<u8>> {
    random_bytes(FILE_ID_LEN)
}

/// Algorithm 1: the key for one object.
fn object_key(file_key: &[u8], id: ObjectId, aes: bool) -> Vec<u8> {
    let number = id.number.to_le_bytes();
    let generation = id.generation.to_le_bytes();
    let salt: &[u8] = if aes { AES_SALT } else { &[] };
    let digest = md5(&[file_key, &number[..3], &generation, salt]);
    digest[..(file_key.len() + OBJECT_KEY_EXTRA).min(MAX_OBJECT_KEY)].to_vec()
}

fn hex_string(bytes: Vec<u8>) -> Object {
    Object::String(PdfString { bytes: Bytes::from(bytes), format: StringFormat::Hexadecimal })
}

/// Applies `transform` to every string in `object`, outside streams.
fn map_strings(object: Object, transform: &impl Fn(&[u8]) -> Result<Vec<u8>>) -> Result<Object> {
    Ok(match object {
        Object::String(string) => {
            Object::String(PdfString { bytes: Bytes::from(transform(&string.bytes)?), format: string.format })
        }
        Object::Array(items) => {
            Object::Array(items.into_iter().map(|item| map_strings(item, transform)).collect::<Result<_>>()?)
        }
        Object::Dictionary(dict) => Object::Dictionary(map_dict_strings(&dict, transform)?),
        Object::Boolean(_)
        | Object::Integer(_)
        | Object::Name(_)
        | Object::Null
        | Object::Real(_)
        | Object::Reference(_)
        | Object::Stream(_) => object,
    })
}

/// Applies `transform` to every string in `dict`, except the `/Contents` of
/// a signature, which is never encrypted.
fn map_dict_strings(dict: &Dictionary, transform: &impl Fn(&[u8]) -> Result<Vec<u8>>) -> Result<Dictionary> {
    let is_signature = dict.has_type(b"Sig") || dict.has_type(b"DocTimeStamp");
    dict.iter()
        .map(|(key, value)| {
            let keep = is_signature && key.as_bytes() == b"Contents";
            let value = if keep { value.clone() } else { map_strings(value.clone(), transform)? };
            Ok((key.clone(), value))
        })
        .collect()
}

/// The method of the crypt filter named by `/StmF` or `/StrF`.
fn crypt_filter_method(encrypt: &Dictionary, which: &[u8]) -> Result<Method> {
    let name = encrypt.get(which).and_then(|value| value.as_name().ok()).unwrap_or(b"Identity");
    if name == b"Identity" {
        return Ok(Method::Identity);
    }
    let filter = encrypt
        .get(b"CF")
        .and_then(|filters| filters.as_dict().ok())
        .and_then(|filters| filters.get(name))
        .and_then(|filter| filter.as_dict().ok());
    let method = filter.and_then(|filter| filter.get(b"CFM")).and_then(|value| value.as_name().ok());
    match method {
        Some(b"AESV2") => Ok(Method::Aes128),
        Some(b"AESV3") => Ok(Method::Aes256),
        Some(b"V2") => Ok(Method::Rc4),
        Some(b"None") | None => Ok(Method::Identity),
        Some(other) => {
            Err(Error::Encryption(EncryptionError::UnknownCryptFilter(String::from_utf8_lossy(other).into_owned())))
        }
    }
}

/// Whether a stream's own `/Crypt` filter says to leave it as it is.
fn uses_identity_crypt_filter(dict: &Dictionary) -> bool {
    let crypt_first = match dict.get(b"Filter") {
        Some(Object::Name(name)) => name.as_bytes() == b"Crypt",
        Some(Object::Array(items)) => items.first().and_then(|item| item.as_name().ok()) == Some(b"Crypt"),
        Some(_) | None => false,
    };
    if !crypt_first {
        return false;
    }
    let params = match dict.get(b"DecodeParms") {
        Some(Object::Array(items)) => items.first().and_then(|item| item.as_dict().ok()),
        Some(other) => other.as_dict().ok(),
        None => None,
    };
    params
        .and_then(|params| params.get(b"Name"))
        .and_then(|name| name.as_name().ok())
        .is_none_or(|name| name == b"Identity")
}
