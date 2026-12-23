//! What the image decoders share: how they fail, how much work they may
//! take, and reading whole bytes.

use std::sync::atomic::{AtomicBool, Ordering};

// ========================================================================
// Constants
// ========================================================================

/// The work of allocating a byte.
pub(super) const BYTE_WORK: u64 = 4;

const CUT_SHORT: Failure = Failure::Damaged("the data is cut short");

// ========================================================================
// Data Structures
// ========================================================================

/// Why an image, or a part of it, cannot be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// The caller cancelled.
    Cancelled,
    /// The data is not as the standard has it.
    Damaged(&'static str),
    /// It takes more work than allowed.
    Exhausted,
}

/// How much more work decoding may take: about one a pixel decoded, one a
/// word drawn and [`BYTE_WORK`] a byte allocated. As what is allocated is
/// paid for, this bounds the memory too.
#[derive(Debug)]
pub(super) struct Work<'a> {
    cancel: Option<&'a AtomicBool>,
    left: u64,
}

/// Reads whole bytes off the front of some data.
#[derive(Clone, Copy, Debug)]
pub(super) struct Fields<'a>(pub(super) &'a [u8]);

// ========================================================================
// Work
// ========================================================================

impl<'a> Work<'a> {
    pub(super) fn new(allowed: u64, cancel: Option<&'a AtomicBool>) -> Self {
        Self { cancel, left: allowed }
    }

    #[cfg(test)]
    pub(super) fn unlimited() -> Self {
        Self::new(u64::MAX, None)
    }

    /// Takes `amount` off what is left, unless that is too little.
    pub(super) fn spend(&mut self, amount: u64) -> Result<(), Failure> {
        if self.cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
            return Err(Failure::Cancelled);
        }
        self.left = self.left.checked_sub(amount).ok_or(Failure::Exhausted)?;
        Ok(())
    }
}

// ========================================================================
// Fields
// ========================================================================

impl<'a> Fields<'a> {
    pub(super) fn take(&mut self, count: usize) -> Result<&'a [u8], Failure> {
        let (taken, rest) = self.0.split_at_checked(count).ok_or(CUT_SHORT)?;
        self.0 = rest;
        Ok(taken)
    }

    pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N], Failure> {
        let (taken, rest) = self.0.split_first_chunk().ok_or(CUT_SHORT)?;
        self.0 = rest;
        Ok(*taken)
    }

    pub(super) fn byte(&mut self) -> Result<u8, Failure> {
        self.array().map(|[byte]| byte)
    }

    pub(super) fn half(&mut self) -> Result<u16, Failure> {
        self.array().map(u16::from_be_bytes)
    }

    pub(super) fn word(&mut self) -> Result<u32, Failure> {
        self.array().map(u32::from_be_bytes)
    }

    pub(super) fn signed_word(&mut self) -> Result<i32, Failure> {
        self.array().map(i32::from_be_bytes)
    }
}
