//! Errors and warnings reported while reading and writing a file.
//!
//! Every fallible call in this crate returns [`Error`](enum@Error). Problems that a
//! lenient read can work around are [`Warning`]s instead: a
//! [`Diagnostics`] collects them, and in strict mode turns each one into
//! [`Error::Strict`]. A page can fail on every operator, so a warning
//! that repeats the one before it is kept once and at most a thousand are
//! kept; the rest are counted.

use std::fmt;
use std::io;
use std::sync::Mutex;
use std::sync::PoisonError;

use thiserror::Error;

use crate::internal::core::syntax::ObjectId;

// ========================================================================
// Constants
// ========================================================================

/// The most warnings a [`Diagnostics`] keeps unless the limits say
/// otherwise.
pub(crate) const DEFAULT_MAX_WARNINGS: usize = 1000;

// ========================================================================
// Data Structures
// ========================================================================

/// The result type of every fallible call in this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why an operation failed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// The caller's cancel flag was set.
    #[error("the operation was cancelled")]
    Cancelled,
    /// The file cannot be decrypted, or saved encrypted.
    #[error("{0}")]
    Encryption(EncryptionError),
    /// A stream filter could not decode its data.
    #[error("{0}")]
    Filter(FilterError),
    /// An image's dictionary describes no image that can be drawn.
    #[error("{0}")]
    Image(ImageError),
    /// Reading or writing the underlying data failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A value the file controls went past a [`crate::internal::core::limits::Limits`] cap.
    #[error("{0}")]
    Limit(LimitExceeded),
    /// An object the file refers to is not in it.
    #[error("object {0} is missing")]
    MissingObject(ObjectId),
    /// A full rewrite of a signed file was asked for without allowing it to
    /// invalidate the signatures.
    #[error("a full rewrite would invalidate the file's signatures")]
    WouldInvalidateSignatures,
    /// A page edit asked for something the document cannot do.
    #[error("cannot edit the pages: {0}")]
    PageEdit(PageEditError),
    /// A warning raised while reading in strict mode.
    #[error("strict mode: {0}")]
    Strict(Warning),
    /// The bytes do not follow PDF syntax.
    #[error("{0}")]
    Syntax(SyntaxError),
    /// The data ended at this offset before the value being parsed did.
    #[error("the data ended at byte {0} too early")]
    UnexpectedEof(u64),
    /// An object has a different type than the place that uses it needs.
    #[error("{0}")]
    WrongType(WrongType),
    /// The cross-reference data is unusable and the file could not be repaired.
    #[error("cannot read the cross-reference data: {0}")]
    Xref(XrefError),
}

/// Why a file cannot be decrypted, or saved encrypted.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncryptionError {
    /// A key or block that the cipher cannot take, as a cut-off AES block.
    #[error("cannot decrypt: {0}")]
    Cipher(&'static str),
    /// The `/Encrypt` dictionary lacks an entry or holds a bad one.
    #[error("the /Encrypt dictionary is malformed: {0}")]
    Malformed(&'static str),
    /// Encrypting a file needs a full rewrite.
    #[error("encrypting a file needs a full rewrite")]
    NeedsFullRewrite,
    /// The system gave no secure random bytes for a new key.
    #[error("no secure random source: {0}")]
    NoRandomSource(String),
    /// A crypt filter method this build does not have, by name.
    #[error("unknown crypt filter method {0}")]
    UnknownCryptFilter(String),
    /// A security handler this build does not have, by name.
    #[error("the {0} security handler is not supported")]
    UnsupportedHandler(String),
    /// A key length, in bits, the standard handler does not allow.
    #[error("unsupported key length of {0} bits")]
    UnsupportedKeyLength(i64),
    /// Neither the user nor the owner password matches.
    #[error("the password is wrong")]
    WrongPassword,
}

/// A stream filter that could not decode its data.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("cannot decode a {filter} stream: {failure}")]
pub struct FilterError {
    /// What went wrong.
    pub failure: FilterFailure,
    /// The filter's name, as `FlateDecode`.
    pub filter: String,
}

/// What went wrong in a [`FilterError`].
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum FilterFailure {
    /// The data is not valid for the filter.
    #[error("{0}")]
    Corrupt(String),
    /// No filter has the name.
    #[error("no filter has that name")]
    Unknown,
    /// The filter needs a feature this build left out.
    #[error("this build cannot run it")]
    Unsupported,
    /// The filter is not one this kind of stream may use, as an image
    /// codec on a content stream.
    #[error("not a filter for this kind of stream")]
    WrongStream,
}

/// An image dictionary that describes no image that can be drawn.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImageError {
    /// The width or height is missing or not positive.
    #[error("an image of no size")]
    NoSize,
    /// A sample layout no image can have.
    #[error("{0}")]
    Samples(SampleLayout),
}

/// The layout of an image's samples, in an [`ImageError`].
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error("an image of {components} components at {bits} bits")]
pub struct SampleLayout {
    /// Bits per sample.
    pub bits: u8,
    /// Samples per pixel.
    pub components: usize,
}

/// Why a page edit cannot be made.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum PageEditError {
    /// A page is held directly in its parent's `/Kids`, not as an object
    /// of its own, so it cannot be moved or copied.
    #[error("a page is held inside its parent, not as an object of its own")]
    DirectPage,
    /// The same page object was given twice.
    #[error("page {0} is listed twice")]
    DuplicatePage(ObjectId),
    /// The catalog has no `/Pages`.
    #[error("the catalog has no page tree")]
    NoPageTree,
    /// A page index past the last page.
    #[error("{0}")]
    NoSuchPage(PageOutOfRange),
    /// An object listed as a page is not a dictionary.
    #[error("object {0} is not a page")]
    NotAPage(ObjectId),
    /// A rotation, in degrees, that is not a multiple of 90.
    #[error("a rotation of {0} is not a multiple of 90")]
    Rotation(u16),
}

/// A page index past the last page, in a [`PageEditError`].
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error("there is no page {index}; the document has {count}")]
pub struct PageOutOfRange {
    /// How many pages the document has.
    pub count: usize,
    /// The index asked for.
    pub index: usize,
}

/// Why the cross-reference data is unusable.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum XrefError {
    /// A cross-reference stream's `/W` is missing or invalid.
    #[error("bad /W in a cross-reference stream")]
    BadWidths,
    /// `startxref` is followed by no offset, or a negative one.
    #[error("startxref has no valid offset")]
    BadStartxref,
    /// Scanning the file found no document catalog.
    #[error("no document catalog was found")]
    NoCatalog,
    /// The trailer has no `/Root`.
    #[error("no /Root")]
    NoRoot,
    /// The file has no `startxref`.
    #[error("no startxref")]
    NoStartxref,
    /// No cross-reference table or stream is at the byte offset given.
    #[error("no cross-reference data at byte {0}")]
    NoXrefAt(u64),
    /// An object, by number, is not where its entry says.
    #[error("object {0} is not at its offset")]
    ObjectNotAtOffset(u32),
    /// An object, by number, is not in the object stream its entry names.
    #[error("object {0} is not in its object stream")]
    ObjectNotInStream(u32),
    /// An object stream, by number, is not in the file.
    #[error("object stream {0} is not in the file")]
    ObjectStreamMissing(u32),
    /// A cross-reference stream numbered past its own `/Size`.
    #[error("{0}")]
    StreamPastSize(StreamPastSize),
}

/// A cross-reference stream numbered past its `/Size`, in an
/// [`XrefError`].
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error("cross-reference stream {number} is past its /Size {size}")]
pub struct StreamPastSize {
    /// The stream's object number.
    pub number: u32,
    /// The largest `/Size` read.
    pub size: i64,
}

/// A cap from [`crate::internal::core::limits::Limits`] that a file went past.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("{kind} is over the limit of {limit}")]
pub struct LimitExceeded {
    /// Which cap was hit.
    pub kind: LimitKind,
    /// The value of the cap.
    pub limit: u64,
}

/// The caps in [`crate::internal::core::limits::Limits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitKind {
    /// Arrays and dictionaries nested inside each other.
    Depth,
    /// Bytes produced by decoding one stream.
    DecodedSize,
    /// The width or height in pixels of a drawn page or image.
    ImageSize,
    /// Content stream operators run for one page.
    Operators,
    /// Bytes decoded for one page: its streams, images and shadings.
    PageDecodedSize,
    /// Pixels on a drawn page, its width times its height.
    PagePixels,
    /// Cross-reference sections linked by `/Prev` and `/XRefStm`.
    XrefChain,
}

/// Bytes that do not follow PDF syntax.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("syntax error at byte {offset}: expected {expected}")]
pub struct SyntaxError {
    /// What the parser was looking for.
    pub expected: &'static str,
    /// The file offset where parsing failed.
    pub offset: u64,
}

/// A problem a lenient read works around.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum Warning {
    /// Part of a content stream could not be read or drawn and was skipped.
    #[error("content stream: {0}")]
    Content(String),
    /// A stream ended at `endobj` with no `endstream`.
    #[error("stream at byte {0} has no endstream")]
    MissingEndstream(u64),
    /// An object was not where the cross-reference data said.
    #[error("object {0} is not at its cross-reference offset")]
    MisplacedObject(ObjectId),
    /// A page tree kid is null; an empty page stands in for it, so the
    /// pages after it keep their numbers.
    #[error("page tree kid {0} is null, so an empty page stands in for it")]
    NullPage(ObjectId),
    /// The cross-reference data was rebuilt by scanning the file.
    #[error("the cross-reference data was rebuilt: {0}")]
    RebuiltXref(String),
    /// An incremental save of a repaired file was written as a full rewrite.
    #[error("the file was repaired, so it was saved as a full rewrite")]
    RewroteRepairedFile,
    /// A stream's `/Length` was wrong and its end was found by searching.
    #[error("stream at byte {0} has a wrong /Length")]
    WrongStreamLength(u64),
}

/// An object of an unexpected type.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("expected {expected}, found {found}")]
pub struct WrongType {
    /// The type the caller needed.
    pub expected: &'static str,
    /// The type the file has.
    pub found: &'static str,
}

/// The warnings a [`Diagnostics`] keeps, and how many it did not.
#[derive(Debug, Default)]
struct WarningLog {
    /// The warnings kept, oldest first, each different from the one
    /// before it.
    kept: Vec<Warning>,
    /// Warnings not kept: a repeat of the one before it, or one past
    /// the cap.
    omitted: u64,
}

/// Collects warnings and applies the lenient or strict policy. A page can
/// fail on every operator, so a warning that repeats the one before it is
/// kept once, and at most `max_warnings` are kept; the rest are counted.
#[derive(Debug)]
pub struct Diagnostics {
    log: Mutex<WarningLog>,
    /// The most warnings kept.
    max_warnings: usize,
    strict: bool,
}

impl Default for Diagnostics {
    fn default() -> Self {
        Self::new(false, DEFAULT_MAX_WARNINGS)
    }
}

// ========================================================================
// Diagnostics
// ========================================================================

impl Diagnostics {
    /// Creates a collector that keeps at most `max_warnings` warnings;
    /// `strict` turns every warning into an error.
    #[must_use]
    pub fn new(strict: bool, max_warnings: usize) -> Self {
        Self { strict, log: Mutex::default(), max_warnings }
    }

    /// Records a warning, or fails with it in strict mode. In lenient mode
    /// a warning that repeats the one before it is counted, not kept, and
    /// so is every warning past the cap.
    pub fn report(&self, warning: Warning) -> Result<()> {
        if self.strict {
            return Err(Error::Strict(warning));
        }
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        if log.kept.last() == Some(&warning) || log.kept.len() >= self.max_warnings {
            log.omitted += 1;
            return Ok(());
        }
        log.kept.push(warning);
        Ok(())
    }

    /// Returns the warnings kept so far.
    #[must_use]
    pub fn warnings(&self) -> Vec<Warning> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).kept.clone()
    }

    /// How many warnings were not kept: repeats of the one before them,
    /// and those past the cap.
    #[must_use]
    pub fn omitted(&self) -> u64 {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).omitted
    }
}

// ========================================================================
// Error
// ========================================================================

impl Error {
    /// A syntax error at `offset`.
    #[must_use]
    pub fn syntax(offset: u64, expected: &'static str) -> Self {
        Self::Syntax(SyntaxError { expected, offset })
    }

    /// A wrong-type error.
    #[must_use]
    pub fn wrong_type(expected: &'static str, found: &'static str) -> Self {
        Self::WrongType(WrongType { expected, found })
    }

    /// A failure of the filter named `filter`.
    #[must_use]
    pub fn filter(filter: impl Into<String>, failure: FilterFailure) -> Self {
        Self::Filter(FilterError { failure, filter: filter.into() })
    }

    /// Corrupt data for the filter named `filter`, for `reason`.
    #[must_use]
    pub fn corrupt(filter: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::filter(filter, FilterFailure::Corrupt(reason.into()))
    }
}

// ========================================================================
// LimitKind
// ========================================================================

impl fmt::Display for LimitKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DecodedSize => "decoded stream size",
            Self::Depth => "nesting depth",
            Self::ImageSize => "image width or height in pixels",
            Self::Operators => "content stream operators",
            Self::PageDecodedSize => "bytes decoded for one page",
            Self::PagePixels => "pixels on a drawn page",
            Self::XrefChain => "cross-reference chain length",
        })
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_warning_repeated_in_a_row_is_kept_once() {
        let diagnostics = Diagnostics::default();
        for _ in 0..3 {
            diagnostics.report(Warning::Content("same".to_owned())).unwrap();
        }
        diagnostics.report(Warning::MissingEndstream(1)).unwrap();
        // The same message again is a new warning after a different one.
        diagnostics.report(Warning::Content("same".to_owned())).unwrap();
        assert_eq!(diagnostics.warnings().len(), 3);
        assert_eq!(diagnostics.omitted(), 2);
    }

    #[test]
    fn test_warnings_past_the_cap_are_counted_not_kept() {
        let diagnostics = Diagnostics::default();
        let reported = u64::try_from(DEFAULT_MAX_WARNINGS).unwrap_or(u64::MAX) + 5;
        for offset in 0..reported {
            diagnostics.report(Warning::WrongStreamLength(offset)).unwrap();
        }
        assert_eq!(diagnostics.warnings().len(), DEFAULT_MAX_WARNINGS);
        assert_eq!(diagnostics.omitted(), 5);
        let last = u64::try_from(DEFAULT_MAX_WARNINGS).unwrap_or(u64::MAX) - 1;
        assert_eq!(diagnostics.warnings().last(), Some(&Warning::WrongStreamLength(last)));
    }
}
