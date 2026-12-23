//! Where the bytes of a file come from.
//!
//! Every read goes through [`DataSource`], so a file is only read where an
//! object is asked for. A program that fetches a file by HTTP range
//! implements the trait over the ranges it has.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;

use crate::internal::core::error::Result;

// ========================================================================
// Constants
// ========================================================================

/// The size of a cached block of a [`FileSource`]; reads longer than this
/// go straight to the file.
const BLOCK_SIZE: usize = 64 * 1024;
/// The number of blocks a [`FileSource`] keeps, 2 MiB in all.
const MAX_CACHED_BLOCKS: usize = 32;

// ========================================================================
// Data Structures
// ========================================================================

/// A file opened from disk, read on demand. Small reads go through a cache
/// of recently read 64 KiB blocks, so reading the many small objects of a
/// page tree costs a few file reads, not one each. What was read from the
/// file is counted, whole blocks included, by [`FileSource::counter`].
#[derive(Debug)]
pub struct FileSource {
    size: u64,
    state: Mutex<FileState>,
}

#[derive(Debug)]
struct FileState {
    /// Cached blocks by block index.
    blocks: HashMap<u64, CachedBlock>,
    /// The bytes read from the file so far.
    bytes_read: Arc<AtomicU64>,
    /// Counts reads, to find the least recently used block.
    clock: u64,
    file: File,
}

#[derive(Debug)]
struct CachedBlock {
    data: Bytes,
    last_used: u64,
}

/// A source that counts the bytes asked of it, which for a source over
/// memory is what an operation needs; for what a [`FileSource`] reads from
/// disk, whole blocks included, ask its own counter.
#[derive(Debug)]
pub struct CountingSource<S> {
    bytes_read: Arc<AtomicU64>,
    inner: S,
}

// ========================================================================
// Traits
// ========================================================================

/// Random access to the bytes of a file.
pub trait DataSource: Send + Sync {
    /// The size of the file in bytes.
    fn size(&self) -> u64;

    /// Reads up to `len` bytes at `offset`; fewer only at the end of the file.
    fn read_at(&self, offset: u64, len: usize) -> Result<Bytes>;
}

// ========================================================================
// Bytes
// ========================================================================

impl DataSource for Bytes {
    fn size(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(self.len());
        let end = start.saturating_add(len).min(self.len());
        Ok(self.slice(start..end))
    }
}

// ========================================================================
// FileSource
// ========================================================================

impl FileSource {
    /// Opens the file at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            size,
            state: Mutex::new(FileState { blocks: HashMap::new(), bytes_read: Arc::default(), clock: 0, file }),
        })
    }

    /// A handle to the count of bytes read from the file so far, whole
    /// blocks included, which stays readable after the source is moved.
    #[must_use]
    pub fn counter(&self) -> Arc<AtomicU64> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&state.bytes_read)
    }
}

impl FileState {
    fn read_exact_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut buffer = vec![0; len];
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(&mut buffer)?;
        self.bytes_read.fetch_add(len as u64, Ordering::Relaxed);
        Ok(buffer)
    }

    /// Block `index` of a file of `size` bytes, from the cache or the file.
    fn block(&mut self, index: u64, size: u64) -> Result<Bytes> {
        self.clock += 1;
        let clock = self.clock;
        if let Some(block) = self.blocks.get_mut(&index) {
            block.last_used = clock;
            return Ok(block.data.clone());
        }
        let start = index * BLOCK_SIZE as u64;
        let len = usize::try_from(size.saturating_sub(start)).map_or(BLOCK_SIZE, |left| left.min(BLOCK_SIZE));
        let data = Bytes::from(self.read_exact_at(start, len)?);
        if self.blocks.len() >= MAX_CACHED_BLOCKS
            && let Some(oldest) = self.blocks.iter().min_by_key(|(_, block)| block.last_used).map(|(&index, _)| index)
        {
            self.blocks.remove(&oldest);
        }
        self.blocks.insert(index, CachedBlock { data: data.clone(), last_used: clock });
        Ok(data)
    }
}

impl DataSource for FileSource {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let available = self.size.saturating_sub(offset);
        let len = usize::try_from(available).map_or(len, |available| available.min(len));
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if len == 0 {
            return Ok(Bytes::new());
        }
        if len > BLOCK_SIZE {
            return Ok(Bytes::from(state.read_exact_at(offset, len)?));
        }
        // A read of at most one block spans at most two. A read inside one
        // block shares its bytes, so an object can keep a block alive; all
        // such blocks together are never more than the file.
        let block_size = BLOCK_SIZE as u64;
        let first = offset / block_size;
        let last = (offset + len as u64 - 1) / block_size;
        if first == last {
            let block = state.block(first, self.size)?;
            let from = usize::try_from(offset - first * block_size).unwrap_or(0);
            return Ok(block.slice(from..(from + len).min(block.len())));
        }
        let mut out = Vec::with_capacity(len);
        for index in first..=last {
            let block = state.block(index, self.size)?;
            let block_start = index * block_size;
            let from = usize::try_from(offset.saturating_sub(block_start)).unwrap_or(0);
            let to = usize::try_from((offset + len as u64 - block_start).min(block.len() as u64)).unwrap_or(0);
            out.extend_from_slice(&block[from..to]);
        }
        Ok(Bytes::from(out))
    }
}

// ========================================================================
// CountingSource
// ========================================================================

impl<S: DataSource> CountingSource<S> {
    /// Wraps `inner`.
    pub fn new(inner: S) -> Self {
        Self { bytes_read: Arc::default(), inner }
    }

    /// A handle to the count, which stays readable after the source is moved.
    #[must_use]
    pub fn counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.bytes_read)
    }
}

impl<S: DataSource> DataSource for CountingSource<S> {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let bytes = self.inner.read_at(offset, len)?;
        self.bytes_read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        Ok(bytes)
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_source_matches_bytes_across_blocks() {
        let data: Vec<u8> = (0..BLOCK_SIZE * 3 + 123).map(|index| u8::try_from(index % 251).unwrap()).collect();
        let path = std::env::temp_dir().join(format!("pdfty-source-{}.bin", std::process::id()));
        std::fs::write(&path, &data).unwrap();
        let file = FileSource::open(&path).unwrap();
        let bytes = Bytes::from(data);
        let reads = [
            (0, 10),
            (BLOCK_SIZE - 5, 10),
            (BLOCK_SIZE * 2 - 1, BLOCK_SIZE),
            (BLOCK_SIZE * 3, 500),
            (7, 3 * BLOCK_SIZE),
        ];
        for (offset, len) in reads {
            assert_eq!(file.read_at(offset as u64, len).unwrap(), bytes.read_at(offset as u64, len).unwrap());
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn test_file_source_counts_whole_blocks_read_once() {
        let data = vec![7_u8; BLOCK_SIZE + 10];
        let path = std::env::temp_dir().join(format!("pdfty-count-{}.bin", std::process::id()));
        std::fs::write(&path, &data).unwrap();
        let file = FileSource::open(&path).unwrap();
        let counter = file.counter();
        let read = || counter.load(Ordering::Relaxed);
        let size = data.len() as u64;
        file.read_at(5, 3).unwrap();
        assert_eq!(read(), BLOCK_SIZE as u64);
        // Into the short last block, which is all of the rest of the file.
        file.read_at((BLOCK_SIZE - 2) as u64, 4).unwrap();
        assert_eq!(read(), size);
        // The same block again is cached, so nothing more is read.
        file.read_at(5, 3).unwrap();
        assert_eq!(read(), size);
        // Longer than a block, so the whole file straight from the file.
        file.read_at(0, 3 * BLOCK_SIZE).unwrap();
        assert_eq!(read(), size * 2);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn test_file_source_evicts_beyond_cache_size() {
        let data = vec![7_u8; BLOCK_SIZE * (MAX_CACHED_BLOCKS + 4)];
        let path = std::env::temp_dir().join(format!("pdfty-evict-{}.bin", std::process::id()));
        std::fs::write(&path, &data).unwrap();
        let file = FileSource::open(&path).unwrap();
        for block in 0..MAX_CACHED_BLOCKS + 4 {
            assert_eq!(file.read_at((block * BLOCK_SIZE) as u64, 1).unwrap()[..], [7]);
        }
        assert_eq!(file.state.lock().unwrap().blocks.len(), MAX_CACHED_BLOCKS);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn test_read_at_clamps_to_end_of_bytes() {
        let source = Bytes::from_static(b"0123456789");
        assert_eq!(&source.read_at(8, 10).unwrap()[..], b"89");
        assert!(source.read_at(20, 4).unwrap().is_empty());
    }
}
