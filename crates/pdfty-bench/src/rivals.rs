//! One adapter per crate, each using its crate's own API for each task.
//!
//! An adapter does only what its crate can do; [`Rival::supports`] says
//! what that is, and the report leaves a crate out of a task's table rather
//! than score it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Result, anyhow, bail};
use bytes::Bytes;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use pdfty::color::Rgba;
use pdfty::model::{
    FontSource, MissingFont, StandardFont, append_pages, extract_pages, page, page_count, set_rotation,
};
use pdfty::render::{RenderOptions, render_page};
use pdfty::text::extract_page_text;
use pdfty::write::SaveMode::{FullRewrite, Incremental};
use pdfty::write::{SaveOptions, save};
use pdfty::{DataSource, FileSource, OpenOptions, Store};

use crate::pixels::Bitmap;
use crate::tags;

// ========================================================================
// Constants
// ========================================================================

/// The resolution the drawing comparison uses.
pub(crate) const RENDER_DPI: u16 = 150;
/// How far the `incremental` task turns the first page.
const TURN_DEGREES: u16 = 90;
const POINTS_PER_INCH: f32 = 72.0;
/// What lopdf's incremental update writes into the document information.
const LOPDF_PRODUCER: &str = "pdfty-bench";

// ========================================================================
// Data Structures
// ========================================================================

/// The crates the harness compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, clap::ValueEnum)]
pub(crate) enum Rival {
    Hayro,
    Lopdf,
    Pdf,
    PdfOxide,
    Pdfty,
}

/// The tasks of the comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Task {
    /// Open the file with the password and write it back unencrypted.
    Decrypt,
    /// Open the file and write an incremental update that changes one object.
    Incremental,
    /// Append every page of the partner file and write the whole file anew.
    Merge,
    /// Open the file and read the page count and the first page's size.
    Open,
    /// Draw a page at [`RENDER_DPI`], opening the file included.
    Render,
    /// Open the file and write it back as a full rewrite.
    Rewrite,
    /// Write a new document holding the middle page of the file.
    Split,
    /// Read the features of a page; `compare` uses it to tag the pages.
    Tags,
    /// Extract a page's text in reading order; `text` scores it.
    Text,
}

/// What one task on one file produced.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    /// The page count and the first page's width and height.
    Pages(PageSummary),
    /// A page drawn over white.
    Rendered(Bitmap),
    /// The features of a page.
    Tagged(Vec<tags::Tag>),
    /// A page's text.
    Text(String),
    /// The bytes of a written file.
    Written(Written),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PageSummary {
    /// The bytes the crate read from the file to open it and load its
    /// first page, where the crate's reader says; `None` where it does not.
    pub(crate) bytes_read: Option<u64>,
    pub(crate) count: usize,
    pub(crate) first_height: f64,
    pub(crate) first_width: f64,
}

/// URW's base 35 fonts, read from a directory, for the fonts a file does
/// not embed: the fonts MuPDF draws them with.
#[derive(Debug)]
struct UrwFonts {
    dir: PathBuf,
}

/// A file a task wrote.
#[derive(Clone, Debug)]
pub(crate) struct Written {
    pub(crate) bytes: Vec<u8>,
    /// Whether the input's bytes start the output, as an incremental
    /// update keeps them.
    pub(crate) prefix: bool,
    /// Whether an incremental save was written as a full rewrite because
    /// the file was repaired on opening, as pdfty does by design.
    pub(crate) rewrote_repaired: bool,
}

/// What a task works on: one file, the page a drawing draws, the partner
/// a merge appends, and the password.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Job<'a> {
    pub(crate) file: &'a Path,
    /// URW's base 35 fonts, which pdfty draws missing fonts with, as
    /// MuPDF does, in place of its own.
    pub(crate) fonts: Option<&'a Path>,
    pub(crate) page: usize,
    pub(crate) partner: Option<&'a Path>,
    pub(crate) password: &'a str,
}

// ========================================================================
// Task
// ========================================================================

impl Task {
    /// Every task a report has a table for.
    pub(crate) const ALL: [Self; 7] =
        [Self::Decrypt, Self::Incremental, Self::Merge, Self::Open, Self::Render, Self::Rewrite, Self::Split];

    /// The task as a report names it.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Decrypt => "Decrypt",
            Self::Incremental => "Incremental save",
            Self::Merge => "Merge",
            Self::Open => "Open",
            Self::Render => "Draw",
            Self::Rewrite => "Full rewrite",
            Self::Split => "Split",
            Self::Tags => "Tags",
            Self::Text => "Text",
        }
    }

    /// The task's argument name.
    pub(crate) fn arg(self) -> &'static str {
        match self {
            Self::Decrypt => "decrypt",
            Self::Incremental => "incremental",
            Self::Merge => "merge",
            Self::Open => "open",
            Self::Render => "render",
            Self::Rewrite => "rewrite",
            Self::Split => "split",
            Self::Tags => "tags",
            Self::Text => "text",
        }
    }
}

// ========================================================================
// Rival
// ========================================================================

impl Rival {
    pub(crate) const ALL: [Self; 5] = [Self::Pdfty, Self::Hayro, Self::Lopdf, Self::Pdf, Self::PdfOxide];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Hayro => "hayro 0.10",
            Self::Lopdf => "lopdf 0.48",
            Self::Pdf => "pdf 0.10",
            Self::PdfOxide => "pdf_oxide 0.3",
            Self::Pdfty => "pdfty",
        }
    }

    /// The crate's argument name.
    pub(crate) fn arg(self) -> &'static str {
        match self {
            Self::Hayro => "hayro",
            Self::Lopdf => "lopdf",
            Self::Pdf => "pdf",
            Self::PdfOxide => "pdf-oxide",
            Self::Pdfty => "pdfty",
        }
    }

    /// Runs `task` on `job`.
    pub(crate) fn run(self, task: Task, job: &Job<'_>) -> Result<Outcome> {
        match (self, task) {
            (Self::Pdfty, Task::Decrypt) => pdfty_decrypt(job),
            (Self::Pdfty, Task::Incremental) => pdfty_incremental(job),
            (Self::Pdfty, Task::Merge) => pdfty_merge(job),
            (Self::Pdfty, Task::Open) => pdfty_open(job),
            (Self::Pdfty, Task::Render) => pdfty_render(job),
            (Self::Pdfty, Task::Rewrite) => pdfty_rewrite(job),
            (Self::Pdfty, Task::Split) => pdfty_split(job),
            (Self::Pdfty, Task::Tags) => pdfty_tags(job),
            (Self::Pdfty, Task::Text) => pdfty_text(job),
            (Self::Hayro, Task::Render) => hayro_render(job),
            (Self::PdfOxide, Task::Decrypt) => pdf_oxide_decrypt(job),
            (Self::PdfOxide, Task::Merge) => pdf_oxide_merge(job),
            (Self::PdfOxide, Task::Open) => pdf_oxide_open(job),
            (Self::PdfOxide, Task::Render) => pdf_oxide_render(job),
            (Self::PdfOxide, Task::Rewrite) => pdf_oxide_rewrite(job),
            (Self::PdfOxide, Task::Split) => pdf_oxide_split(job),
            (Self::PdfOxide, Task::Text) => pdf_oxide_text(job),
            (Self::Lopdf, Task::Decrypt) => lopdf_decrypt(job),
            (Self::Lopdf, Task::Incremental) => lopdf_incremental(job),
            (Self::Lopdf, Task::Open) => lopdf_open(job),
            (Self::Lopdf, Task::Rewrite) => lopdf_rewrite(job),
            (Self::Lopdf, Task::Split) => lopdf_split(job),
            (Self::Pdf, Task::Incremental) => pdf_incremental(job),
            (Self::Pdf, Task::Open) => pdf_open(job),
            (Self::Pdf, Task::Rewrite) => pdf_rewrite(job),
            (Self::Hayro | Self::Lopdf | Self::Pdf | Self::PdfOxide, Task::Tags) => bail!("not supported"),
            (Self::Hayro, _)
            | (Self::Lopdf | Self::Pdf, Task::Render | Task::Merge | Task::Text)
            | (Self::Pdf, Task::Decrypt | Task::Split) => {
                bail!("not supported")
            }
            (Self::PdfOxide, Task::Incremental) => bail!("not supported"),
        }
    }

    /// Whether the crate can do `task` at all; the others are left out of
    /// that task's table.
    pub(crate) fn supports(self, task: Task) -> bool {
        match (self, task) {
            (Self::Pdfty, _) => true,
            (Self::Hayro, Task::Render) => true,
            (Self::Hayro, _) => false,
            (Self::Lopdf, Task::Render | Task::Merge | Task::Tags | Task::Text) => false,
            (Self::Lopdf, _) => true,
            (Self::Pdf, Task::Decrypt | Task::Merge | Task::Render | Task::Split | Task::Tags | Task::Text) => false,
            (Self::Pdf, _) => true,
            (Self::PdfOxide, Task::Incremental | Task::Tags) => false,
            (Self::PdfOxide, _) => true,
        }
    }
}

// ========================================================================
// Jobs
// ========================================================================

impl Job<'_> {
    /// The partner file, when the task needs one.
    fn partner(&self) -> Result<&Path> {
        self.partner.ok_or_else(|| anyhow!("no partner file was given"))
    }

    /// The file's bytes.
    fn input(&self) -> Result<Vec<u8>> {
        Ok(std::fs::read(self.file)?)
    }
}

/// A written file of `bytes`, noting whether the input starts it.
fn written(bytes: Vec<u8>, input: &[u8]) -> Outcome {
    let prefix = !input.is_empty() && bytes.starts_with(input);
    Outcome::Written(Written { bytes, prefix, rewrote_repaired: false })
}

// ========================================================================
// pdfty
// ========================================================================

impl FontSource for UrwFonts {
    fn font(&self, font: &MissingFont<'_>) -> Option<Bytes> {
        let file = match font.standard {
            StandardFont::Courier => "NimbusMonoPS-Regular",
            StandardFont::CourierBold => "NimbusMonoPS-Bold",
            StandardFont::CourierBoldOblique => "NimbusMonoPS-BoldItalic",
            StandardFont::CourierOblique => "NimbusMonoPS-Italic",
            StandardFont::Helvetica => "NimbusSans-Regular",
            StandardFont::HelveticaBold => "NimbusSans-Bold",
            StandardFont::HelveticaBoldOblique => "NimbusSans-BoldItalic",
            StandardFont::HelveticaOblique => "NimbusSans-Italic",
            StandardFont::Symbol => "StandardSymbolsPS",
            StandardFont::TimesBold => "NimbusRoman-Bold",
            StandardFont::TimesBoldItalic => "NimbusRoman-BoldItalic",
            StandardFont::TimesItalic => "NimbusRoman-Italic",
            StandardFont::TimesRoman => "NimbusRoman-Regular",
            StandardFont::ZapfDingbats => "D050000L",
        };
        fs::read(self.dir.join(format!("{file}.otf"))).ok().map(Bytes::from)
    }
}

fn pdfty_store(source: impl DataSource + 'static, password: &str) -> Result<Store> {
    Ok(Store::open(source, pdfty_options(password))?)
}

fn pdfty_options(password: &str) -> OpenOptions {
    OpenOptions::default().with_password((!password.is_empty()).then(|| password.as_bytes().to_vec()))
}

fn pdfty_open(job: &Job<'_>) -> Result<Outcome> {
    let source = FileSource::open(job.file)?;
    let bytes_read = source.counter();
    let store = pdfty_store(source, job.password)?;
    let count = page_count(&store)?;
    let first = page(&store, 0)?.map(|first| first.media_box(&store)).transpose()?;
    Ok(Outcome::Pages(PageSummary {
        bytes_read: Some(bytes_read.load(Ordering::Relaxed)),
        count,
        first_height: first.map_or(0.0, |media| media.height()),
        first_width: first.map_or(0.0, |media| media.width()),
    }))
}

fn pdfty_render(job: &Job<'_>) -> Result<Outcome> {
    let mut options = pdfty_options(job.password);
    if let Some(fonts) = job.fonts {
        options = options.with_font_source(Arc::new(UrwFonts { dir: fonts.to_path_buf() }));
    }
    let store = Store::open(FileSource::open(job.file)?, options)?;
    let page = page(&store, job.page)?.ok_or_else(|| anyhow!("the file has no page {}", job.page))?;
    let options = RenderOptions { background: Rgba { a: 1.0, b: 1.0, g: 1.0, r: 1.0 }, dpi: f32::from(RENDER_DPI) };
    let bitmap = render_page(&store, &page, &options)?;
    Ok(Outcome::Rendered(Bitmap::from_rgba(bitmap.width, bitmap.height, &bitmap.data)))
}

fn pdfty_rewrite(job: &Job<'_>) -> Result<Outcome> {
    let store = pdfty_store(FileSource::open(job.file)?, job.password)?;
    let options = SaveOptions::default().with_allow_invalidating_signatures(true);
    Ok(written(save(&store, FullRewrite, &options)?, &job.input()?))
}

fn pdfty_decrypt(job: &Job<'_>) -> Result<Outcome> {
    let store = pdfty_store(FileSource::open(job.file)?, job.password)?;
    let options = SaveOptions::default().with_allow_invalidating_signatures(true).with_encryption(None);
    Ok(written(save(&store, FullRewrite, &options)?, &job.input()?))
}

fn pdfty_incremental(job: &Job<'_>) -> Result<Outcome> {
    let mut store = pdfty_store(FileSource::open(job.file)?, job.password)?;
    if page_count(&store)? > 0 {
        set_rotation(&mut store, 0, TURN_DEGREES)?;
    }
    let options = SaveOptions::default().with_allow_invalidating_signatures(true);
    let mut outcome = written(save(&store, Incremental, &options)?, &job.input()?);
    if let Outcome::Written(written) = &mut outcome {
        written.rewrote_repaired = store.is_repaired();
    }
    Ok(outcome)
}

fn pdfty_merge(job: &Job<'_>) -> Result<Outcome> {
    let partner = job.partner()?;
    let mut target = pdfty_store(FileSource::open(job.file)?, job.password)?;
    let source = pdfty_store(FileSource::open(partner)?, job.password)?;
    let indices: Vec<usize> = (0..page_count(&source)?).collect();
    append_pages(&mut target, &source, &indices)?;
    let options = SaveOptions::default().with_allow_invalidating_signatures(true);
    Ok(written(save(&target, FullRewrite, &options)?, &job.input()?))
}

fn pdfty_split(job: &Job<'_>) -> Result<Outcome> {
    let store = pdfty_store(FileSource::open(job.file)?, job.password)?;
    let extracted = extract_pages(&store, &[middle_page(&store)?])?;
    let options = SaveOptions::default().with_allow_invalidating_signatures(true);
    Ok(written(save(&extracted, FullRewrite, &options)?, &job.input()?))
}

fn pdfty_tags(job: &Job<'_>) -> Result<Outcome> {
    let store = pdfty_store(FileSource::open(job.file)?, job.password)?;
    let page = page(&store, job.page)?.ok_or_else(|| anyhow!("the file has no page {}", job.page))?;
    Ok(Outcome::Tagged(tags::page_tags(&store, &page)))
}

fn pdfty_text(job: &Job<'_>) -> Result<Outcome> {
    let store = pdfty_store(FileSource::open(job.file)?, job.password)?;
    let page = page(&store, job.page)?.ok_or_else(|| anyhow!("the file has no page {}", job.page))?;
    Ok(Outcome::Text(extract_page_text(&store, &page)?.plain_text()))
}

/// The page a split extracts: the middle one.
fn middle_page(store: &Store) -> Result<usize> {
    let count = page_count(store)?;
    if count == 0 {
        bail!("the file has no pages");
    }
    Ok(count / 2)
}

// ========================================================================
// lopdf
// ========================================================================

fn lopdf_load(path: &Path, password: &str) -> Result<lopdf::Document> {
    Ok(if password.is_empty() {
        lopdf::Document::load(path)?
    } else {
        lopdf::Document::load_with_password(path, password)?
    })
}

fn lopdf_open(job: &Job<'_>) -> Result<Outcome> {
    let document = lopdf_load(job.file, job.password)?;
    let pages = document.get_pages();
    let first = pages.values().next().map(|&id| lopdf_media_box(&document, id)).transpose()?.flatten();
    Ok(Outcome::Pages(PageSummary {
        bytes_read: None,
        count: pages.len(),
        first_height: first.map_or(0.0, |[_, bottom, _, top]| top - bottom),
        first_width: first.map_or(0.0, |[left, _, right, _]| right - left),
    }))
}

/// lopdf has no inherited-attribute lookup, so this walks `/Parent` itself.
fn lopdf_media_box(document: &lopdf::Document, page: lopdf::ObjectId) -> Result<Option<[f64; 4]>> {
    let mut node = document.get_dictionary(page)?;
    for _ in 0..64 {
        if let Ok(media) = node.get(b"MediaBox") {
            let media = document.dereference(media)?.1.as_array()?;
            let numbers: Vec<f64> = media.iter().filter_map(|value| value.as_float().ok().map(f64::from)).collect();
            return Ok(<[f64; 4]>::try_from(numbers).ok());
        }
        let Ok(parent) = node.get(b"Parent").and_then(lopdf::Object::as_reference) else { return Ok(None) };
        node = document.get_dictionary(parent)?;
    }
    Ok(None)
}

fn lopdf_rewrite(job: &Job<'_>) -> Result<Outcome> {
    let mut document = lopdf_load(job.file, job.password)?;
    let mut out = Vec::new();
    document.save_to(&mut out)?;
    Ok(written(out, &job.input()?))
}

fn lopdf_decrypt(job: &Job<'_>) -> Result<Outcome> {
    lopdf_rewrite(job)
}

fn lopdf_split(job: &Job<'_>) -> Result<Outcome> {
    let mut document = lopdf_load(job.file, job.password)?;
    let pages = document.get_pages();
    let keep = middle_page_number(pages.len()).ok_or_else(|| anyhow!("the file has no pages"))?;
    let remove: Vec<u32> = pages.keys().copied().filter(|&number| number != keep).collect();
    document.delete_pages(&remove);
    let mut out = Vec::new();
    document.save_to(&mut out)?;
    Ok(written(out, &job.input()?))
}

/// An incremental update with a new document information dictionary, the one
/// object lopdf changes.
fn lopdf_incremental(job: &Job<'_>) -> Result<Outcome> {
    let input = job.input()?;
    let previous = lopdf_load(job.file, job.password)?;
    let mut document = lopdf::IncrementalDocument::create_from(input.clone(), previous);
    let info = document.new_document.add_object(lopdf::dictionary! { "Producer" => String::from(LOPDF_PRODUCER) });
    document.new_document.trailer.set("Info", lopdf::Object::Reference(info));
    let mut out = Vec::new();
    document.save_to(&mut out)?;
    Ok(written(out, &input))
}

// ========================================================================
// pdf
// ========================================================================

fn pdf_open(job: &Job<'_>) -> Result<Outcome> {
    let file = pdf::file::FileOptions::cached().password(job.password.as_bytes()).open(job.file)?;
    let count = file.num_pages();
    let first = if count > 0 { Some(file.get_page(0)?.media_box()?) } else { None };
    Ok(Outcome::Pages(PageSummary {
        bytes_read: None,
        count: usize::try_from(count)?,
        first_height: first.map_or(0.0, |media| f64::from(media.top - media.bottom).abs()),
        first_width: first.map_or(0.0, |media| f64::from(media.right - media.left).abs()),
    }))
}

fn pdf_rewrite(job: &Job<'_>) -> Result<Outcome> {
    // `rebuild` is the full rewrite; `save_to` the incremental update.
    let mut file = pdf::file::FileOptions::cached().password(job.password.as_bytes()).open(job.file)?;
    Ok(written(file.rebuild()?, &job.input()?))
}

/// `save_to` appends an incremental update to a path, so the bytes are read
/// back from there.
fn pdf_incremental(job: &Job<'_>) -> Result<Outcome> {
    let mut file = pdf::file::FileOptions::cached().password(job.password.as_bytes()).open(job.file)?;
    let path = job.file.with_extension("pdfty-bench-incremental.pdf");
    let result = file.save_to(&path);
    let bytes = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    result?;
    Ok(written(bytes?, &job.input()?))
}

// ========================================================================
// pdf_oxide
// ========================================================================

/// Opens with pdf_oxide, authenticating if the file is encrypted.
fn pdf_oxide_document(path: &Path, password: &str) -> Result<pdf_oxide::PdfDocument> {
    let document = pdf_oxide::PdfDocument::open(path).map_err(|error| anyhow!("{error}"))?;
    if !password.is_empty() && !document.authenticate(password.as_bytes()).map_err(|error| anyhow!("{error}"))? {
        bail!("the password is wrong");
    }
    Ok(document)
}

fn pdf_oxide_open(job: &Job<'_>) -> Result<Outcome> {
    let document = pdf_oxide_document(job.file, job.password)?;
    let count = document.page_count().map_err(|error| anyhow!("{error}"))?;
    let first =
        if count > 0 { Some(document.get_page_media_box(0).map_err(|error| anyhow!("{error}"))?) } else { None };
    Ok(Outcome::Pages(PageSummary {
        bytes_read: None,
        count,
        first_height: first.map_or(0.0, |(_, bottom, _, top)| f64::from(top - bottom).abs()),
        first_width: first.map_or(0.0, |(left, _, right, _)| f64::from(right - left).abs()),
    }))
}

fn pdf_oxide_rewrite(job: &Job<'_>) -> Result<Outcome> {
    let document = pdf_oxide_document(job.file, job.password)?;
    let mut editor = pdf_oxide::editor::DocumentEditor::from_document(document).map_err(|error| anyhow!("{error}"))?;
    Ok(written(editor.save_to_bytes().map_err(|error| anyhow!("{error}"))?, &job.input()?))
}

fn pdf_oxide_decrypt(job: &Job<'_>) -> Result<Outcome> {
    pdf_oxide_rewrite(job)
}

fn pdf_oxide_merge(job: &Job<'_>) -> Result<Outcome> {
    let partner = job.partner()?;
    let bytes = pdf_oxide::api::merge_pdfs(&[job.file, partner]).map_err(|error| anyhow!("{error}"))?;
    Ok(written(bytes, &job.input()?))
}

fn pdf_oxide_split(job: &Job<'_>) -> Result<Outcome> {
    let document = pdf_oxide_document(job.file, job.password)?;
    let count = document.page_count().map_err(|error| anyhow!("{error}"))?;
    if count == 0 {
        bail!("the file has no pages");
    }
    let mut editor = pdf_oxide::editor::DocumentEditor::from_document(document).map_err(|error| anyhow!("{error}"))?;
    let bytes = editor.extract_pages_to_bytes(&[count / 2]).map_err(|error| anyhow!("{error}"))?;
    Ok(written(bytes, &job.input()?))
}

/// pdf_oxide's default extraction, the one its documentation offers first.
fn pdf_oxide_text(job: &Job<'_>) -> Result<Outcome> {
    let document = pdf_oxide_document(job.file, job.password)?;
    Ok(Outcome::Text(document.extract_text(job.page).map_err(|error| anyhow!("{error}"))?))
}

fn pdf_oxide_render(job: &Job<'_>) -> Result<Outcome> {
    let document = pdf_oxide_document(job.file, job.password)?;
    let mut options = pdf_oxide::rendering::RenderOptions::default();
    options.dpi = u32::from(RENDER_DPI);
    options.format = pdf_oxide::rendering::ImageFormat::RawRgba8;
    let image = pdf_oxide::rendering::render_page(&document, job.page, &options).map_err(|error| anyhow!("{error}"))?;
    // Premultiplied, but over an opaque background every pixel is opaque.
    Ok(Outcome::Rendered(Bitmap::from_rgba(image.width, image.height, &image.data)))
}

// ========================================================================
// hayro
// ========================================================================

fn hayro_render(job: &Job<'_>) -> Result<Outcome> {
    let data = std::fs::read(job.file)?;
    let pdf = Pdf::new_with_password(std::sync::Arc::new(data), job.password).map_err(|error| anyhow!("{error:?}"))?;
    let page = pdf.pages().get(job.page).ok_or_else(|| anyhow!("the file has no page {}", job.page))?;
    let scale = f32::from(RENDER_DPI) / POINTS_PER_INCH;
    let pixmap_settings = PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE };
    let cache = RenderCache::new();
    let pixmap =
        hayro::render(page, &cache, &InterpreterSettings::default(), &RenderSettings::default(), &pixmap_settings);
    let (width, height) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
    // Premultiplied, but over an opaque background every pixel is opaque.
    Ok(Outcome::Rendered(Bitmap::from_rgba(width, height, pixmap.data_as_u8_slice())))
}

// ========================================================================
// Pages
// ========================================================================

/// The 1-based number of the middle page of `count` pages, from 1.
fn middle_page_number(count: usize) -> Option<u32> {
    (count > 0).then(|| u32::try_from(count / 2).unwrap_or(u32::MAX) + 1)
}
