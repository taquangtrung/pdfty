//! The PDF object types.
//!
//! Objects own their data and are not tied to the file's lifetime. Stream
//! and string bytes are [`Bytes`], cheap shared slices of the source.

use std::borrow::Borrow;
use std::fmt;

use bytes::Bytes;
use foldhash::fast::RandomState;
use indexmap::IndexMap;

use crate::internal::core::error::{Error, Result};

// ========================================================================
// Data Structures
// ========================================================================

/// A PDF object.
#[derive(Clone, Debug, PartialEq)]
pub enum Object {
    /// An array of objects.
    Array(Vec<Object>),
    /// `true` or `false`.
    Boolean(bool),
    /// A dictionary.
    Dictionary(Dictionary),
    /// An integer.
    Integer(i64),
    /// A name, such as `/Type`.
    Name(Name),
    /// `null`.
    Null,
    /// A real number.
    Real(f64),
    /// A reference to an indirect object, such as `12 0 R`.
    Reference(ObjectId),
    /// A stream: a dictionary and its still-encoded data.
    Stream(Stream),
    /// A string, literal or hexadecimal.
    String(PdfString),
}

/// A dictionary that keeps its keys in file order, so a save writes them back
/// the way they were. Keys are hashed with foldhash, which is fast and
/// seeded per process, so a hostile file cannot choose colliding keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dictionary(IndexMap<Name, Object, RandomState>);

/// A name, stored decoded: `/A#20B` holds the bytes `A B`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name(Vec<u8>);

/// The number and generation of an indirect object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId {
    /// The generation number.
    pub generation: u16,
    /// The object number.
    pub number: u32,
}

/// A string's bytes and the syntax it was written in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfString {
    /// The decoded bytes.
    pub bytes: Bytes,
    /// Whether it was written as a literal or a hexadecimal string.
    pub format: StringFormat,
}

/// A stream's dictionary and encoded data.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    /// The data as stored in the file, before any filter is applied.
    pub data: Bytes,
    /// The stream dictionary.
    pub dict: Dictionary,
}

/// How a string was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringFormat {
    /// `<48656C6C6F>`.
    Hexadecimal,
    /// `(Hello)`.
    Literal,
}

// ========================================================================
// Object
// ========================================================================

impl Object {
    /// The name of the object's type, for error messages.
    #[must_use]
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Array(_) => "array",
            Self::Boolean(_) => "boolean",
            Self::Dictionary(_) => "dictionary",
            Self::Integer(_) => "integer",
            Self::Name(_) => "name",
            Self::Null => "null",
            Self::Real(_) => "real",
            Self::Reference(_) => "reference",
            Self::Stream(_) => "stream",
            Self::String(_) => "string",
        }
    }

    /// The integer value.
    pub fn as_integer(&self) -> Result<i64> {
        match self {
            Self::Integer(value) => Ok(*value),
            other => Err(Error::wrong_type("integer", other.type_name())),
        }
    }

    /// The value of an integer or real as a real.
    pub fn as_number(&self) -> Result<f64> {
        match self {
            #[expect(clippy::cast_precision_loss, reason = "PDF numbers are reals")]
            Self::Integer(value) => Ok(*value as f64),
            Self::Real(value) => Ok(*value),
            other => Err(Error::wrong_type("number", other.type_name())),
        }
    }

    /// The name's bytes.
    pub fn as_name(&self) -> Result<&[u8]> {
        match self {
            Self::Name(name) => Ok(name.as_bytes()),
            other => Err(Error::wrong_type("name", other.type_name())),
        }
    }

    /// The array's items.
    pub fn as_array(&self) -> Result<&[Object]> {
        match self {
            Self::Array(items) => Ok(items),
            other => Err(Error::wrong_type("array", other.type_name())),
        }
    }

    /// The dictionary, or a stream's dictionary.
    pub fn as_dict(&self) -> Result<&Dictionary> {
        match self {
            Self::Dictionary(dict) => Ok(dict),
            Self::Stream(stream) => Ok(&stream.dict),
            other => Err(Error::wrong_type("dictionary", other.type_name())),
        }
    }

    /// The stream.
    pub fn as_stream(&self) -> Result<&Stream> {
        match self {
            Self::Stream(stream) => Ok(stream),
            other => Err(Error::wrong_type("stream", other.type_name())),
        }
    }

    /// The referenced object's id, if this is a reference.
    #[must_use]
    pub fn as_reference(&self) -> Option<ObjectId> {
        if let Self::Reference(id) = self { Some(*id) } else { None }
    }
}

impl From<Dictionary> for Object {
    fn from(dict: Dictionary) -> Self {
        Self::Dictionary(dict)
    }
}

impl From<Name> for Object {
    fn from(name: Name) -> Self {
        Self::Name(name)
    }
}

impl From<ObjectId> for Object {
    fn from(id: ObjectId) -> Self {
        Self::Reference(id)
    }
}

impl From<i64> for Object {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

// ========================================================================
// Dictionary
// ========================================================================

impl Dictionary {
    /// Creates an empty dictionary.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The value for `key`, if present.
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<&Object> {
        self.0.get(key)
    }

    /// Sets `key` to `value`, keeping the key's place if it was present.
    pub fn insert(&mut self, key: impl Into<Name>, value: impl Into<Object>) {
        self.0.insert(key.into(), value.into());
    }

    /// Removes `key`, keeping the order of the other keys.
    pub fn remove(&mut self, key: &[u8]) -> Option<Object> {
        self.0.shift_remove(key)
    }

    /// The entries in file order.
    pub fn iter(&self) -> impl Iterator<Item = (&Name, &Object)> {
        self.0.iter()
    }

    /// The number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the dictionary has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the dictionary's `/Type` is `type_name`.
    #[must_use]
    pub fn has_type(&self, type_name: &[u8]) -> bool {
        self.get(b"Type").and_then(|value| value.as_name().ok()) == Some(type_name)
    }
}

impl FromIterator<(Name, Object)> for Dictionary {
    fn from_iter<I: IntoIterator<Item = (Name, Object)>>(entries: I) -> Self {
        Self(entries.into_iter().collect())
    }
}

// ========================================================================
// Name
// ========================================================================

impl Name {
    /// The decoded bytes of the name.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Borrow<[u8]> for Name {
    fn borrow(&self) -> &[u8] {
        &self.0
    }
}

impl From<&[u8]> for Name {
    fn from(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }
}

impl<const N: usize> From<&[u8; N]> for Name {
    fn from(bytes: &[u8; N]) -> Self {
        Self(bytes.to_vec())
    }
}

impl From<Vec<u8>> for Name {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

// ========================================================================
// ObjectId
// ========================================================================

impl ObjectId {
    /// The id of object `number` at `generation`.
    #[must_use]
    pub const fn new(number: u32, generation: u16) -> Self {
        Self { generation, number }
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} R", self.number, self.generation)
    }
}

// ========================================================================
// PdfString
// ========================================================================

impl PdfString {
    /// A literal string holding `bytes`.
    #[must_use]
    pub fn literal(bytes: impl Into<Bytes>) -> Self {
        Self { bytes: bytes.into(), format: StringFormat::Literal }
    }
}

// ========================================================================
// Stream
// ========================================================================

impl Stream {
    /// A stream with `dict` and encoded `data`; `/Length` is set from the data.
    #[must_use]
    pub fn new(mut dict: Dictionary, data: impl Into<Bytes>) -> Self {
        let data = data.into();
        dict.insert(b"Length", i64::try_from(data.len()).unwrap_or(i64::MAX));
        Self { data, dict }
    }
}
