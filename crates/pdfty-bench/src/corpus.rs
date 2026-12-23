//! Generated corpora for the comparison, so every result can be reproduced
//! from the repository alone.
//!
//! The performance set is 52 files: ten page counts, each written five
//! ways (a cross-reference table, object streams, MuPDF's compressed and
//! linearized output, and an incremental update), and two encrypted with
//! AES, which [`CORPUS_PASSWORD`] opens. The hostile set damages
//! two small files byte by byte and adds hand-built files aimed at
//! recursion, cycles, decompression bombs, absurd sizes, a page that warns
//! on every operator and transparency groups nested without end.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use miniz_oxide::deflate::compress_to_vec_zlib;
use pdfty::model::set_rotation;
use pdfty::write::{Encryption, EncryptionAlgorithm, SaveMode, SaveOptions, save};
use pdfty::{Dictionary, FileSource, Limits, Name, Object, ObjectId, OpenOptions, Store, Stream};

// ========================================================================
// Constants
// ========================================================================

const PERFORMANCE_PAGES: [usize; 10] = [1, 3, 10, 30, 100, 300, 1000, 2000, 3000, 5000];
/// The password the generated encrypted files open with.
pub(crate) const CORPUS_PASSWORD: &str = "pdfty";
const ENCRYPTED_PAGES: usize = 3;
/// The encrypted files of the performance set, by name and cipher.
const ENCRYPTED: [(&str, EncryptionAlgorithm); 2] =
    [("encrypted-aes128", EncryptionAlgorithm::Aes128), ("encrypted-aes256", EncryptionAlgorithm::Aes256)];
const HOSTILE_BASE_PAGES: usize = 10;
const PAGE_TREE_FANOUT: usize = 10;
const LINES_PER_PAGE: usize = 40;
const LETTER: [i64; 4] = [0, 0, 612, 792];
const A4: [i64; 4] = [0, 0, 595, 842];
const TRUNCATION_PERCENTS: [usize; 4] = [25, 50, 75, 95];
const SHIFT_JUNK: &[u8] = b"%junk inserted before the header shifts every offset\n";
const GARBAGE_TAIL: &[u8] = b"\x00\xFFgarbage after the end of the file\x00";
const BYTE_FLIPS: usize = 64;
const LCG_MULTIPLIER: u64 = 6_364_136_223_846_793_005;
const LCG_INCREMENT: u64 = 1_442_695_040_888_963_407;
const NESTING_DEPTH: usize = 100_000;
const BOMB_SIZE: usize = 64 * 1024 * 1024;
const HUGE_KIDS: usize = 1_000_000;
const HUGE_NAME_LEN: usize = 1024 * 1024;
const FLATE_LEVEL: u8 = 6;
const FONTLESS_TEXT_OPERATORS: usize = 100_000;
const GROUP_PAGE_SIDE: i64 = 2_000;
const HUGE_PAGE_SIDE: i64 = 30_000;
const FIRST_FORM_NUMBER: usize = 5;
const NESTED_GROUPS: usize = 64;

// ========================================================================
// Data Structures
// ========================================================================

/// How a performance file is written.
#[derive(Clone, Copy, Debug)]
enum Writer {
    /// pdfty, after an incremental update that rotates page 1.
    Incremental,
    /// MuPDF `clean -z`.
    MupdfCompressed,
    /// MuPDF `clean -l -z`.
    MupdfLinearized,
    /// pdfty with object streams and compression.
    ObjectStreams,
    /// pdfty with a cross-reference table.
    Table,
}

/// One object of a hand-built file.
struct RawObject {
    body: Vec<u8>,
    number: u32,
}

// ========================================================================
// Corpus
// ========================================================================

/// Writes `performance/` and `hostile/` under `out`.
pub(crate) fn make_corpus(out: &Path) -> Result<()> {
    if Command::new("mutool").arg("-v").output().is_err() {
        bail!("mutool (MuPDF) is needed to write the corpus");
    }
    let performance = out.join("performance");
    let hostile = out.join("hostile");
    fs::create_dir_all(&performance)?;
    fs::create_dir_all(&hostile)?;
    for (index, &pages) in PERFORMANCE_PAGES.iter().enumerate() {
        let media = if index % 2 == 0 { LETTER } else { A4 };
        for writer in [
            Writer::Table,
            Writer::ObjectStreams,
            Writer::MupdfCompressed,
            Writer::MupdfLinearized,
            Writer::Incremental,
        ] {
            let path = performance.join(format!("{pages:05}-pages-{}.pdf", writer.name()));
            write_document(&path, pages, media, writer)?;
        }
    }
    for (name, algorithm) in ENCRYPTED {
        let store = build_document(ENCRYPTED_PAGES, LETTER)?;
        let password = CORPUS_PASSWORD.as_bytes().to_vec();
        let encryption = Encryption::new(algorithm, password.clone(), password);
        let options = SaveOptions::default().with_encryption(Some(encryption));
        fs::write(performance.join(format!("{name}.pdf")), save(&store, SaveMode::FullRewrite, &options)?)?;
    }
    for writer in [Writer::Table, Writer::ObjectStreams] {
        let path = hostile.join(format!("base-{}.pdf", writer.name()));
        write_document(&path, HOSTILE_BASE_PAGES, LETTER, writer)?;
        let base = fs::read(&path)?;
        for (name, damaged) in damaged_copies(&base) {
            fs::write(hostile.join(format!("{}-{name}.pdf", writer.name())), damaged)?;
        }
    }
    for (name, data) in hand_built_files() {
        fs::write(hostile.join(format!("built-{name}.pdf")), data)?;
    }
    Ok(())
}

// ========================================================================
// Writer
// ========================================================================

impl Writer {
    fn name(self) -> &'static str {
        match self {
            Self::Incremental => "incremental",
            Self::MupdfCompressed => "mupdf-compressed",
            Self::MupdfLinearized => "mupdf-linearized",
            Self::ObjectStreams => "object-streams",
            Self::Table => "table",
        }
    }
}

fn write_document(path: &Path, pages: usize, media: [i64; 4], writer: Writer) -> Result<()> {
    let store = build_document(pages, media)?;
    let compact = SaveOptions::default().with_compress_streams(true).with_object_streams(true);
    match writer {
        Writer::Table => fs::write(path, save(&store, SaveMode::FullRewrite, &SaveOptions::default())?)?,
        Writer::ObjectStreams => fs::write(path, save(&store, SaveMode::FullRewrite, &compact)?)?,
        Writer::Incremental => {
            fs::write(path, save(&store, SaveMode::FullRewrite, &SaveOptions::default())?)?;
            let mut reopened = Store::open(FileSource::open(path)?, OpenOptions::default())?;
            set_rotation(&mut reopened, 0, 90)?;
            fs::write(path, save(&reopened, SaveMode::Incremental, &SaveOptions::default())?)?;
        }
        Writer::MupdfCompressed | Writer::MupdfLinearized => {
            let plain = path.with_extension("plain.pdf");
            fs::write(&plain, save(&store, SaveMode::FullRewrite, &SaveOptions::default())?)?;
            let flags: &[&str] = if matches!(writer, Writer::MupdfLinearized) { &["-l", "-z"] } else { &["-z"] };
            let status = Command::new("mutool").arg("clean").args(flags).arg(&plain).arg(path).status()?;
            fs::remove_file(&plain)?;
            if !status.success() {
                bail!("mutool clean failed on {}", path.display());
            }
        }
    }
    Ok(())
}

/// A document of `pages` pages with a balanced page tree, an inherited
/// media box and font, and a content stream of text per page.
fn build_document(pages: usize, media: [i64; 4]) -> Result<Store> {
    let mut store = Store::new(Limits::default());
    let catalog = store.catalog()?;
    let root = catalog.as_dict()?.get(b"Pages").and_then(Object::as_reference).context("no page tree")?;
    let font = store.insert(dict(vec![
        (b"Type", name(b"Font")),
        (b"Subtype", name(b"Type1")),
        (b"BaseFont", name(b"Helvetica")),
    ]));
    let mut level: Vec<ObjectId> = (0..pages)
        .map(|index| {
            let contents = store.insert(Object::Stream(Stream::new(Dictionary::new(), page_text(index, pages))));
            store.insert(dict(vec![(b"Type", name(b"Page")), (b"Contents", Object::Reference(contents))]))
        })
        .collect();
    let mut counts = vec![1_i64; pages];
    while level.len() > PAGE_TREE_FANOUT {
        let mut parents = Vec::new();
        let mut parent_counts = Vec::new();
        for (chunk, chunk_counts) in level.chunks(PAGE_TREE_FANOUT).zip(counts.chunks(PAGE_TREE_FANOUT)) {
            let count: i64 = chunk_counts.iter().sum();
            let parent = store.insert(dict(vec![
                (b"Type", name(b"Pages")),
                (b"Kids", Object::Array(chunk.iter().copied().map(Object::Reference).collect())),
                (b"Count", Object::Integer(count)),
            ]));
            set_parent(&mut store, chunk, parent)?;
            parents.push(parent);
            parent_counts.push(count);
        }
        level = parents;
        counts = parent_counts;
    }
    let resources = dict(vec![(b"Font", dict(vec![(b"F1", Object::Reference(font))]))]);
    store.update(
        root,
        dict(vec![
            (b"Type", name(b"Pages")),
            (b"Kids", Object::Array(level.iter().copied().map(Object::Reference).collect())),
            (b"Count", Object::Integer(i64::try_from(pages)?)),
            (b"MediaBox", Object::Array(media.map(Object::Integer).to_vec())),
            (b"Resources", resources),
        ]),
    );
    set_parent(&mut store, &level, root)?;
    let info =
        store.insert(dict(vec![(b"Title", Object::String(pdfty::PdfString::literal(format!("{pages} pages"))))]));
    store.set_trailer_key(b"Info", Object::Reference(info));
    Ok(store)
}

fn set_parent(store: &mut Store, kids: &[ObjectId], parent: ObjectId) -> Result<()> {
    for &kid in kids {
        let mut kid_dict = store.get(kid)?.as_dict()?.clone();
        kid_dict.insert(b"Parent", Object::Reference(parent));
        store.update(kid, Object::Dictionary(kid_dict));
    }
    Ok(())
}

fn page_text(index: usize, pages: usize) -> Vec<u8> {
    let mut text = String::from("BT /F1 11 Tf 72 740 Td 14 TL\n");
    for line in 0..LINES_PER_PAGE {
        let _ = writeln!(
            text,
            "(Page {} of {pages}, line {line}: the quick brown fox jumps over the lazy dog.) '",
            index + 1
        );
    }
    text.push_str("ET\n");
    text.into_bytes()
}

fn dict(entries: Vec<(&[u8], Object)>) -> Object {
    Object::Dictionary(entries.into_iter().map(|(key, value)| (Name::from(key), value)).collect())
}

fn name(value: &[u8]) -> Object {
    Object::Name(Name::from(value))
}

// ========================================================================
// Damage
// ========================================================================

/// Copies of `base` with one kind of damage each, by name.
fn damaged_copies(base: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut copies: Vec<(String, Vec<u8>)> = TRUNCATION_PERCENTS
        .iter()
        .map(|percent| (format!("truncated-{percent}"), base[..base.len() * percent / 100].to_vec()))
        .collect();
    copies.push(("shifted".to_owned(), [SHIFT_JUNK, base].concat()));
    copies.push(("garbage-tail".to_owned(), [base, GARBAGE_TAIL].concat()));
    copies.push(("startxref-past-end".to_owned(), replace_last(base, b"startxref\n", b"startxref\n99999999999\n%")));
    copies.push(("no-xref-keyword".to_owned(), replace_all(base, b"xref\n", b"xreF\n")));
    copies.push(("no-endobj".to_owned(), replace_all(base, b"endobj", b"      ")));
    copies.push(("no-endstream".to_owned(), replace_all(base, b"endstream", b"         ")));
    copies.push(("wrong-lengths".to_owned(), wrong_lengths(base)));
    copies.push(("flipped-bytes".to_owned(), flipped_bytes(base)));
    copies.push(("no-root".to_owned(), replace_all(base, b"/Root", b"/Rooo")));
    copies.push(("huge-count".to_owned(), replace_all(base, b"/Count 10", b"/Count 2147483647")));
    copies
}

fn replace_all(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut rest = data;
    while let Some(at) = rest.windows(from.len()).position(|window| window == from) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(to);
        rest = &rest[at + from.len()..];
    }
    out.extend_from_slice(rest);
    out
}

fn replace_last(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    match data.windows(from.len()).rposition(|window| window == from) {
        Some(at) => [&data[..at], to, &data[at + from.len()..]].concat(),
        None => data.to_vec(),
    }
}

/// Every `/Length n` set to 5.
fn wrong_lengths(data: &[u8]) -> Vec<u8> {
    const KEY: &[u8] = b"/Length ";
    let mut out = Vec::with_capacity(data.len());
    let mut rest = data;
    while let Some(at) = rest.windows(KEY.len()).position(|window| window == KEY) {
        out.extend_from_slice(&rest[..at + KEY.len()]);
        rest = &rest[at + KEY.len()..];
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if digits > 0 {
            out.push(b'5');
            rest = &rest[digits..];
        }
    }
    out.extend_from_slice(rest);
    out
}

/// `BYTE_FLIPS` bytes inverted at fixed pseudo-random places.
fn flipped_bytes(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    let mut state = 1_u64;
    for _ in 0..BYTE_FLIPS {
        state = state.wrapping_mul(LCG_MULTIPLIER).wrapping_add(LCG_INCREMENT);
        let at = usize::try_from(state >> 33).unwrap_or(0) % out.len().max(1);
        if let Some(byte) = out.get_mut(at) {
            *byte = !*byte;
        }
    }
    out
}

// ========================================================================
// Hand-built files
// ========================================================================

fn hand_built_files() -> Vec<(&'static str, Vec<u8>)> {
    let catalog =
        |pages: &str| RawObject { body: format!("<</Type /Catalog /Pages {pages}>>").into_bytes(), number: 1 };
    let page = |number: u32, parent: u32| RawObject {
        body: format!("<</Type /Page /Parent {parent} 0 R /MediaBox [0 0 612 792]>>").into_bytes(),
        number,
    };
    let nested = format!(
        "<</Type /Pages /Kids [3 0 R] /Count 1 /Deep {}{}>>",
        "[".repeat(NESTING_DEPTH),
        "]".repeat(NESTING_DEPTH)
    );
    let huge_kids = format!("<</Type /Pages /Count {HUGE_KIDS} /Kids [{}]>>", "3 0 R ".repeat(HUGE_KIDS));
    let huge_name = format!("<</Type /Pages /Kids [3 0 R] /Count 1 /{} 1>>", "N".repeat(HUGE_NAME_LEN));
    vec![
        (
            "deep-nesting",
            raw_pdf(vec![catalog("2 0 R"), RawObject { body: nested.into_bytes(), number: 2 }, page(3, 2)]),
        ),
        (
            "page-tree-cycle",
            raw_pdf(vec![
                catalog("2 0 R"),
                RawObject { body: b"<</Type /Pages /Kids [3 0 R 4 0 R] /Count 2>>".to_vec(), number: 2 },
                page(3, 2),
                RawObject { body: b"<</Type /Pages /Parent 2 0 R /Kids [2 0 R] /Count 1>>".to_vec(), number: 4 },
            ]),
        ),
        (
            "reference-cycle",
            raw_pdf(vec![
                catalog("2 0 R"),
                RawObject { body: b"4 0 R".to_vec(), number: 2 },
                RawObject { body: b"5 0 R".to_vec(), number: 4 },
                RawObject { body: b"2 0 R".to_vec(), number: 5 },
            ]),
        ),
        (
            "huge-kids",
            raw_pdf(vec![catalog("2 0 R"), RawObject { body: huge_kids.into_bytes(), number: 2 }, page(3, 2)]),
        ),
        (
            "huge-name",
            raw_pdf(vec![catalog("2 0 R"), RawObject { body: huge_name.into_bytes(), number: 2 }, page(3, 2)]),
        ),
        ("flate-bomb", flate_bomb()),
        ("huge-xref-stream", huge_xref_stream()),
        ("huge-page", huge_page()),
        ("nested-groups", nested_groups()),
        ("text-without-font", text_without_font()),
    ]
}

/// A file whose catalog and pages sit in an object stream that inflates to
/// `BOMB_SIZE` bytes.
fn flate_bomb() -> Vec<u8> {
    let members: [&[u8]; 3] = [
        b"<</Type /Catalog /Pages 3 0 R>> ",
        b"<</Type /Pages /Kids [4 0 R] /Count 1>> ",
        b"<</Type /Page /Parent 3 0 R /MediaBox [0 0 612 792]>> ",
    ];
    let mut header = String::new();
    let mut offset = 0;
    for (number, member) in (2..).zip(members) {
        let _ = write!(header, "{number} {offset} ");
        offset += member.len();
    }
    let mut plain = Vec::with_capacity(BOMB_SIZE);
    plain.extend_from_slice(header.as_bytes());
    plain.extend_from_slice(&members.concat());
    plain.resize(BOMB_SIZE, b' ');
    let data = compress_to_vec_zlib(&plain, FLATE_LEVEL);
    let mut stream =
        format!("<</Type /ObjStm /N 3 /First {} /Filter /FlateDecode /Length {}>>\nstream\n", header.len(), data.len())
            .into_bytes();
    stream.extend_from_slice(&data);
    stream.extend_from_slice(b"\nendstream");
    let mut out = b"%PDF-1.5\n".to_vec();
    let stream_offset = out.len();
    out.extend_from_slice(b"1 0 obj\n");
    out.extend_from_slice(&stream);
    out.extend_from_slice(b"\nendobj\n");
    xref_stream_tail(out, &[(1, stream_offset)], &[(2, 0), (3, 1), (4, 2)], 1, 5)
}

/// A cross-reference stream that claims two billion entries.
fn huge_xref_stream() -> Vec<u8> {
    let mut out = b"%PDF-1.5\n".to_vec();
    out.extend_from_slice(b"1 0 obj\n<</Type /Catalog /Pages 2 0 R>>\nendobj\n");
    let xref_offset = out.len();
    let data = compress_to_vec_zlib(&[1, 0, 0, 0, 9], FLATE_LEVEL);
    out.extend_from_slice(
        format!(
            "3 0 obj\n<</Type /XRef /Size 2147483647 /W [1 8 8] /Root 1 0 R /Filter /FlateDecode /Length {}>>\nstream\n",
            data.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&data);
    out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes());
    out
}

/// The body of a stream object: `dictionary`, then `data` between
/// `stream` and `endstream`.
fn stream_object(dictionary: &str, data: &[u8]) -> Vec<u8> {
    let mut body = format!("{dictionary}\nstream\n").into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\nendstream");
    body
}

/// A file of one page, object 3, over a flat page tree, with `rest` as
/// the objects after it, numbered from 4.
fn one_page_pdf(page: &[u8], rest: Vec<RawObject>) -> Vec<u8> {
    let mut objects = vec![
        RawObject { body: b"<</Type /Catalog /Pages 2 0 R>>".to_vec(), number: 1 },
        RawObject { body: b"<</Type /Pages /Kids [3 0 R] /Count 1>>".to_vec(), number: 2 },
        RawObject { body: page.to_vec(), number: 3 },
    ];
    objects.extend(rest);
    raw_pdf(objects)
}

/// A page whose only content shows text with no font selected: every
/// operator warns, and Flate packs `FONTLESS_TEXT_OPERATORS` of them into
/// a few kilobytes, so a list of warnings that grows with them leads from
/// a small file to memory.
fn text_without_font() -> Vec<u8> {
    let plain = b"(x) Tj ".repeat(FONTLESS_TEXT_OPERATORS);
    let data = compress_to_vec_zlib(&plain, FLATE_LEVEL);
    let stream = stream_object(&format!("<</Length {} /Filter /FlateDecode>>", data.len()), &data);
    let page = b"<</Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R>>";
    one_page_pdf(page, vec![RawObject { body: stream, number: 4 }])
}

/// A page whose sides at 150 dpi stay under a rasterizer's own limit
/// while their product goes past any sane cap on a page's pixels.
fn huge_page() -> Vec<u8> {
    let page = format!("<</Type /Page /Parent 2 0 R /MediaBox [0 0 {HUGE_PAGE_SIDE} {HUGE_PAGE_SIDE}]>>");
    one_page_pdf(page.as_bytes(), Vec::new())
}

/// `NESTED_GROUPS` form XObjects, each in a transparency group and each
/// drawing the next over the whole page, so a renderer that gives every
/// group a layer of its own stacks one page-sized layer per group.
fn nested_groups() -> Vec<u8> {
    let page = format!(
        "<</Type /Page /Parent 2 0 R /MediaBox [0 0 {GROUP_PAGE_SIDE} {GROUP_PAGE_SIDE}] /Resources <</XObject <</Fm0 {FIRST_FORM_NUMBER} 0 R>>>> /Contents 4 0 R>>"
    );
    let first = "q /Fm0 Do Q";
    let contents = stream_object(&format!("<</Length {}>>", first.len()), first.as_bytes());
    let mut rest = vec![RawObject { body: contents, number: 4 }];
    for index in 0..NESTED_GROUPS {
        let last = index + 1 == NESTED_GROUPS;
        let content = if last {
            format!("0 0 1 rg 0 0 {GROUP_PAGE_SIDE} {GROUP_PAGE_SIDE} re f")
        } else {
            format!("q /Fm{} Do Q", index + 1)
        };
        let next = if last { String::new() } else { format!("/Fm{} {} 0 R", index + 1, FIRST_FORM_NUMBER + index + 1) };
        let dictionary = format!(
            "<</Type /XObject /Subtype /Form /BBox [0 0 {GROUP_PAGE_SIDE} {GROUP_PAGE_SIDE}] /Group <</S /Transparency /CS /DeviceRGB>> /Resources <</XObject <<{next}>>>> /Length {}>>",
            content.len()
        );
        let number = u32::try_from(FIRST_FORM_NUMBER + index).unwrap_or(u32::MAX);
        rest.push(RawObject { body: stream_object(&dictionary, content.as_bytes()), number });
    }
    one_page_pdf(page.as_bytes(), rest)
}

/// Appends a cross-reference stream as object `own_number` and the end of
/// the file. `in_file` lists objects by offset; `compressed` lists members
/// of object stream `stream` by index.
fn xref_stream_tail(
    mut out: Vec<u8>,
    in_file: &[(u32, usize)],
    compressed: &[(u32, u32)],
    stream: u32,
    own_number: u32,
) -> Vec<u8> {
    let size = own_number + 1;
    let mut rows = vec![[0_u8, 0, 0, 0, 0, 0]; usize::try_from(size).unwrap_or(0)];
    rows[0] = [0, 0, 0, 0, 0xFF, 0xFF];
    for &(number, offset) in in_file {
        let offset = u32::try_from(offset).unwrap_or(0).to_be_bytes();
        rows[number as usize] = [1, offset[0], offset[1], offset[2], offset[3], 0];
    }
    for &(number, index) in compressed {
        let stream = stream.to_be_bytes();
        rows[number as usize] = [2, stream[0], stream[1], stream[2], stream[3], u8::try_from(index).unwrap_or(0)];
    }
    let own_offset = u32::try_from(out.len()).unwrap_or(0).to_be_bytes();
    rows[own_number as usize] = [1, own_offset[0], own_offset[1], own_offset[2], own_offset[3], 0];
    let data: Vec<u8> = rows.concat();
    let xref_offset = out.len();
    out.extend_from_slice(
        format!(
            "{own_number} 0 obj\n<</Type /XRef /Size {size} /W [1 4 1] /Root 2 0 R /Length {}>>\nstream\n",
            data.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&data);
    out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes());
    out
}

/// A file of `objects` with a cross-reference table and `1 0 R` as root.
fn raw_pdf(objects: Vec<RawObject>) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for object in &objects {
        offsets.push((object.number, out.len()));
        out.extend_from_slice(format!("{} 0 obj\n", object.number).as_bytes());
        out.extend_from_slice(&object.body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let size = objects.iter().map(|object| object.number).max().unwrap_or(0) + 1;
    let xref_offset = out.len();
    let mut table = format!("xref\n0 {size}\n0000000000 65535 f \n");
    for number in 1..size {
        match offsets.iter().find(|(candidate, _)| *candidate == number) {
            Some((_, offset)) => {
                let _ = writeln!(table, "{offset:010} 00000 n ");
            }
            None => table.push_str("0000000000 00000 f \n"),
        }
    }
    let _ = write!(table, "trailer\n<</Size {size} /Root 1 0 R>>\nstartxref\n{xref_offset}\n%%EOF\n");
    out.extend_from_slice(table.as_bytes());
    out
}
