//! A PDF document: the one type most programs start from.

use std::path::Path;

#[cfg(feature = "content")]
use crate::internal::content::text::{PageText, TextMatch, extract_page_text};
use crate::internal::core::error::Result;
use crate::internal::core::model::{Page, page, page_count, pages};
use crate::internal::core::source::{DataSource, FileSource};
use crate::internal::core::store::{OpenOptions, Store};
use crate::internal::core::write::{SaveMode, SaveOptions, save};
#[cfg(feature = "render")]
use crate::internal::render::{Bitmap, Placement, RenderOptions, render_page, render_page_at};
use bytes::Bytes;

// ========================================================================
// Data Structures
// ========================================================================

/// An open PDF document.
///
/// It covers the common tasks: pages, their text, drawing them, and saving.
/// The functions of [`model`](crate::model) read the rest of the document
/// and edit it through [`store`](Self::store) and
/// [`store_mut`](Self::store_mut).
#[derive(Debug)]
pub struct Document {
    store: Store,
}

// ========================================================================
// Document
// ========================================================================

impl Document {
    /// Opens the file at `path`, with the default options: no password
    /// and the default [`Limits`](crate::Limits).
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(FileSource::open(path)?, OpenOptions::default())
    }

    /// Opens a document read through `source`, with `options`, as for a
    /// password or tighter limits.
    pub fn open_with(source: impl DataSource + 'static, options: OpenOptions) -> Result<Self> {
        Ok(Self { store: Store::open(source, options)? })
    }

    /// The document whose objects `store` holds.
    #[cfg(feature = "edit")]
    pub(crate) fn from_store(store: Store) -> Self {
        Self { store }
    }

    /// Opens a document held in memory.
    pub fn from_bytes(data: Vec<u8>, options: OpenOptions) -> Result<Self> {
        Self::open_with(Bytes::from(data), options)
    }

    /// The object store the document is read from and edited in.
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The object store, to edit the document.
    pub fn store_mut(&mut self) -> &mut Store {
        &mut self.store
    }

    /// How many pages the document has.
    pub fn page_count(&self) -> Result<usize> {
        page_count(&self.store)
    }

    /// The page at `index`, from 0, or `None` past the last page.
    pub fn page(&self, index: usize) -> Result<Option<Page>> {
        page(&self.store, index)
    }

    /// Every page, in order.
    pub fn pages(&self) -> Result<Vec<Page>> {
        pages(&self.store)
    }

    /// The document as a file: an incremental update of the file it was
    /// opened from, or a full rewrite.
    pub fn save(&self, mode: SaveMode, options: &SaveOptions) -> Result<Vec<u8>> {
        save(&self.store, mode, options)
    }

    /// The text of `page`, in reading order.
    #[cfg(feature = "content")]
    pub fn page_text(&self, page: &Page) -> Result<PageText> {
        extract_page_text(&self.store, page)
    }

    /// Every match of `query` in the text of `page`, with its boxes: see
    /// [`PageText::search`].
    #[cfg(feature = "content")]
    pub fn search_page(&self, page: &Page, query: &str, case_sensitive: bool) -> Result<Vec<TextMatch>> {
        Ok(self.page_text(page)?.search(query, case_sensitive))
    }

    /// `page` drawn to pixels.
    #[cfg(feature = "render")]
    pub fn render_page(&self, page: &Page, options: &RenderOptions) -> Result<Bitmap> {
        render_page(&self.store, page, options)
    }

    /// The part of `page` that `placement` puts on its canvas, drawn to
    /// pixels: see [`render_page_at`].
    #[cfg(feature = "render")]
    pub fn render_page_at(&self, page: &Page, placement: &Placement) -> Result<Bitmap> {
        render_page_at(&self.store, page, placement)
    }
}
