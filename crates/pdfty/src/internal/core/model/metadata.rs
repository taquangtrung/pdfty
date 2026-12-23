//! Document metadata from the trailer `/Info` dictionary and catalog
//! `/Metadata` XMP stream, and both written again in step.

use std::fmt::Write as _;

use crate::internal::core::error::Result;
use crate::internal::core::filter::{decode, filter_steps};
use crate::internal::core::model::catalog::edit_catalog;
use crate::internal::core::model::encode_text;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Name, Object, Stream};

// ========================================================================
// Constants
// ========================================================================

/// The XMP packet around the properties.
const XMP_HEADER: &str = "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
<rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\">\n";
const XMP_FOOTER: &str = "</rdf:Description>\n</rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>";

/// The digits of each part of a PDF date after `D:`, in order: year,
/// month, day, hour, minute, second.
const DATE_PARTS: [usize; 6] = [4, 2, 2, 2, 2, 2];

// ========================================================================
// Data Structures
// ========================================================================

/// Document metadata from the `/Info` dictionary and optional XMP stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    /// Document author (`/Author` or `dc:creator`).
    pub author: Option<String>,
    /// Creation date string (`/CreationDate` or `xmp:CreateDate`).
    pub creation_date: Option<String>,
    /// Application that created the original document (`/Creator` or `xmp:CreatorTool`).
    pub creator: Option<String>,
    /// Document keywords (`/Keywords` or `pdf:Keywords`).
    pub keywords: Option<String>,
    /// Modification date string (`/ModDate` or `xmp:ModifyDate`).
    pub mod_date: Option<String>,
    /// Application that produced the PDF (`/Producer` or `pdf:Producer`).
    pub producer: Option<String>,
    /// Document subject (`/Subject` or `dc:description`).
    pub subject: Option<String>,
    /// Document title (`/Title` or `dc:title`).
    pub title: Option<String>,
    /// Raw UTF-8 XMP packet from the catalog's `/Metadata` stream, if present.
    pub xmp: Option<String>,
}

typed_dictionary! {
    /// The trailer `/Info` dictionary.
    struct InfoDict {
        author: Option<String> = b"Author",
        creation_date: Option<String> = b"CreationDate",
        creator: Option<String> = b"Creator",
        keywords: Option<String> = b"Keywords",
        mod_date: Option<String> = b"ModDate",
        producer: Option<String> = b"Producer",
        subject: Option<String> = b"Subject",
        title: Option<String> = b"Title",
    }
}

// ========================================================================
// Reading
// ========================================================================

/// Reads document metadata from the trailer `/Info` dictionary and catalog
/// `/Metadata` XMP stream; `/Info` values are filled in by XMP when absent.
pub fn metadata(store: &Store) -> Result<Metadata> {
    let mut out = match store.trailer().get(b"Info") {
        Some(info) => match store.resolve(info)?.as_dict() {
            Ok(dict) => read_info(store, dict)?,
            Err(_) => Metadata::default(),
        },
        None => Metadata::default(),
    };
    if let Some(xmp) = read_xmp(store)? {
        fill_from_xmp(&xmp, &mut out);
        out.xmp = Some(xmp);
    }
    Ok(out)
}

// ========================================================================
// Writing
// ========================================================================

/// Writes `metadata` as the document's `/Info` dictionary and as an XMP
/// packet in the catalog's `/Metadata`, so readers of either agree. A
/// field that is `None` is left out of both; [`Metadata::xmp`] is ignored,
/// as the packet is made from the fields. Dates are PDF date strings,
/// such as `D:20261222093000+07'00'`, and go to XMP in ISO 8601.
pub fn set_metadata(store: &mut Store, metadata: &Metadata) -> Result<()> {
    let info: Dictionary = info_fields(metadata)
        .into_iter()
        .filter_map(|(key, value)| Some((Name::from(key), Object::String(encode_text(value?)))))
        .collect();
    if let Some(id) = store.trailer().get(b"Info").and_then(Object::as_reference) {
        store.update(id, Object::Dictionary(info));
    } else {
        let id = store.insert(Object::Dictionary(info));
        store.set_trailer_key(b"Info", Object::Reference(id));
    }
    let dict = Dictionary::from_iter([
        (Name::from(b"Type"), Object::Name(Name::from(b"Metadata"))),
        (Name::from(b"Subtype"), Object::Name(Name::from(b"XML"))),
    ]);
    let packet = Object::Stream(Stream::new(dict, xmp_packet(metadata).into_bytes()));
    edit_catalog(store, |store, catalog| {
        if let Some(id) = catalog.get(b"Metadata").and_then(Object::as_reference) {
            store.update(id, packet);
        } else {
            let id = store.insert(packet);
            catalog.insert(b"Metadata", Object::Reference(id));
        }
        Ok(())
    })
}

/// The `/Info` keys and the fields they hold.
fn info_fields(metadata: &Metadata) -> [(&'static [u8], Option<&str>); 8] {
    [
        (b"Author", metadata.author.as_deref()),
        (b"CreationDate", metadata.creation_date.as_deref()),
        (b"Creator", metadata.creator.as_deref()),
        (b"Keywords", metadata.keywords.as_deref()),
        (b"ModDate", metadata.mod_date.as_deref()),
        (b"Producer", metadata.producer.as_deref()),
        (b"Subject", metadata.subject.as_deref()),
        (b"Title", metadata.title.as_deref()),
    ]
}

/// The XMP packet holding the fields of `metadata`.
fn xmp_packet(metadata: &Metadata) -> String {
    let mut out = String::from(XMP_HEADER);
    let mut element = |tag: &str, value: Option<&str>, container: Option<&str>| {
        let Some(value) = value else { return };
        let value = escape_xml(value);
        let _ = match container {
            Some("rdf:Alt") => {
                writeln!(out, "<{tag}><rdf:Alt><rdf:li xml:lang=\"x-default\">{value}</rdf:li></rdf:Alt></{tag}>")
            }
            Some(container) => writeln!(out, "<{tag}><{container}><rdf:li>{value}</rdf:li></{container}></{tag}>"),
            None => writeln!(out, "<{tag}>{value}</{tag}>"),
        };
    };
    element("dc:title", metadata.title.as_deref(), Some("rdf:Alt"));
    element("dc:creator", metadata.author.as_deref(), Some("rdf:Seq"));
    element("dc:description", metadata.subject.as_deref(), Some("rdf:Alt"));
    element("pdf:Keywords", metadata.keywords.as_deref(), None);
    element("pdf:Producer", metadata.producer.as_deref(), None);
    element("xmp:CreatorTool", metadata.creator.as_deref(), None);
    let created = metadata.creation_date.as_deref().and_then(iso_date);
    element("xmp:CreateDate", created.as_deref(), None);
    let modified = metadata.mod_date.as_deref().and_then(iso_date);
    element("xmp:ModifyDate", modified.as_deref(), None);
    out.push_str(XMP_FOOTER);
    out
}

/// A PDF date string in ISO 8601, as XMP writes dates: as many parts as
/// the date gives, and its offset from UT if it has one. `None` when it
/// is not a date.
fn iso_date(date: &str) -> Option<String> {
    let mut rest = date.strip_prefix("D:").unwrap_or(date);
    let mut parts = Vec::with_capacity(DATE_PARTS.len());
    for digits in DATE_PARTS {
        match rest.get(..digits) {
            Some(part) if part.bytes().all(|byte| byte.is_ascii_digit()) => {
                parts.push(part);
                rest = &rest[digits..];
            }
            _ => break,
        }
    }
    let mut out = match parts.as_slice() {
        [year] => (*year).to_owned(),
        [year, month] => format!("{year}-{month}"),
        [year, month, day] => format!("{year}-{month}-{day}"),
        // XMP takes a time only with its minutes.
        [year, month, day, hour] => format!("{year}-{month}-{day}T{hour}:00"),
        [year, month, day, hour, minute] => format!("{year}-{month}-{day}T{hour}:{minute}"),
        [year, month, day, hour, minute, second, ..] => format!("{year}-{month}-{day}T{hour}:{minute}:{second}"),
        [] => return None,
    };
    if parts.len() > DATE_PARTS.len() / 2 {
        let zone: String = rest.chars().filter(|ch| *ch != '\'').collect();
        match zone.as_bytes() {
            [b'Z', ..] => out.push('Z'),
            [sign @ (b'+' | b'-'), hours @ ..] if hours.len() >= 2 && hours[..2].iter().all(u8::is_ascii_digit) => {
                let minutes = zone.get(3..5).filter(|minutes| minutes.bytes().all(|byte| byte.is_ascii_digit()));
                let _ = write!(out, "{}{}:{}", char::from(*sign), &zone[1..3], minutes.unwrap_or("00"));
            }
            _ => {}
        }
    }
    Some(out)
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn read_info(store: &Store, dict: &Dictionary) -> Result<Metadata> {
    let info = InfoDict::read(store, dict)?;
    Ok(Metadata {
        author: info.author,
        creation_date: info.creation_date,
        creator: info.creator,
        keywords: info.keywords,
        mod_date: info.mod_date,
        producer: info.producer,
        subject: info.subject,
        title: info.title,
        xmp: None,
    })
}

fn read_xmp(store: &Store) -> Result<Option<String>> {
    let catalog = store.catalog()?;
    let Some(entry) = catalog.as_dict()?.get(b"Metadata") else { return Ok(None) };
    let resolved = store.resolve(entry)?;
    let Ok(stream) = resolved.as_stream() else { return Ok(None) };
    let steps = filter_steps(&stream.dict)?;
    let decoded = decode(stream.data.clone(), &steps, store.limits())?;
    Ok(Some(String::from_utf8_lossy(&decoded.data).into_owned()))
}

/// Fills missing metadata fields from common XMP elements (`dc:*`, `pdf:*`, `xmp:*`).
fn fill_from_xmp(xmp: &str, out: &mut Metadata) {
    if out.title.is_none() {
        out.title = extract_xmp_text(xmp, "dc:title");
    }
    if out.author.is_none() {
        out.author = extract_xmp_text(xmp, "dc:creator");
    }
    if out.subject.is_none() {
        out.subject = extract_xmp_text(xmp, "dc:description");
    }
    if out.keywords.is_none() {
        out.keywords = extract_xmp_text(xmp, "pdf:Keywords");
    }
    if out.creator.is_none() {
        out.creator = extract_xmp_text(xmp, "xmp:CreatorTool");
    }
    if out.producer.is_none() {
        out.producer = extract_xmp_text(xmp, "pdf:Producer");
    }
    if out.creation_date.is_none() {
        out.creation_date = extract_xmp_text(xmp, "xmp:CreateDate");
    }
    if out.mod_date.is_none() {
        out.mod_date = extract_xmp_text(xmp, "xmp:ModifyDate");
    }
}

/// Extracts text from an XMP element `<tag ...>...</tag>` (including nested
/// `<rdf:li>` items) or attribute `tag="..."`, unescaping basic XML entities.
fn extract_xmp_text(xmp: &str, tag: &str) -> Option<String> {
    if let Some(body) = element_body(xmp, tag) {
        let value = element_body(body, "rdf:li").unwrap_or(body).trim();
        if !value.is_empty() {
            return Some(unescape_xml(value));
        }
    }
    let attr_prefix = format!("{tag}=\"");
    let start = xmp.find(&attr_prefix)? + attr_prefix.len();
    let end = xmp[start..].find('"')? + start;
    let value = xmp[start..end].trim();
    (!value.is_empty()).then(|| unescape_xml(value))
}

fn element_body<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let after_name = &xml[start + open.len()..];
    // Ensure we matched the full tag name, not a prefix of another tag.
    let next = after_name.chars().next()?;
    if !matches!(next, '>' | ' ' | '\t' | '\n' | '\r' | '/') {
        return None;
    }
    let close_open = after_name.find('>')?;
    if after_name[..close_open].ends_with('/') {
        return None;
    }
    let body_start = start + open.len() + close_open + 1;
    let close_tag = format!("</{tag}>");
    let body_end = xml[body_start..].find(&close_tag)? + body_start;
    Some(&xml[body_start..body_end])
}

fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::core::limits::Limits;

    #[test]
    fn test_set_metadata_writes_info_and_xmp_that_read_back_alike() {
        let mut store = Store::new(Limits::default());
        let written = Metadata {
            author: Some("Ada <Lovelace> & co".to_owned()),
            creation_date: Some("D:20261222093000+07'00'".to_owned()),
            title: Some("Été".to_owned()),
            ..Metadata::default()
        };
        set_metadata(&mut store, &written).unwrap();
        let read = metadata(&store).unwrap();
        assert_eq!((read.title, read.author), (written.title.clone(), written.author.clone()));
        let xmp = read.xmp.unwrap();
        // The XMP alone gives the same fields, the date in ISO 8601.
        let mut from_xmp = Metadata::default();
        fill_from_xmp(&xmp, &mut from_xmp);
        assert_eq!((from_xmp.title, from_xmp.author), (written.title, written.author));
        assert_eq!(from_xmp.creation_date.as_deref(), Some("2026-12-22T09:30:00+07:00"));
        // Writing again replaces both, leaving out what is now `None`.
        set_metadata(&mut store, &Metadata { subject: Some("S".to_owned()), ..Metadata::default() }).unwrap();
        let read = metadata(&store).unwrap();
        assert_eq!((read.title, read.subject.as_deref()), (None, Some("S")));
    }

    #[test]
    fn test_iso_date_keeps_the_parts_a_pdf_date_gives() {
        assert_eq!(iso_date("D:2026").as_deref(), Some("2026"));
        assert_eq!(iso_date("D:20261222").as_deref(), Some("2026-12-22"));
        assert_eq!(iso_date("D:202612220930Z").as_deref(), Some("2026-12-22T09:30Z"));
        assert_eq!(iso_date("D:20261222093005-05'30").as_deref(), Some("2026-12-22T09:30:05-05:30"));
        assert_eq!(iso_date("yesterday"), None);
    }

    #[test]
    fn test_xmp_fills_missing_fields_without_overwriting_info() {
        let xmp = r#"
            <x:xmpmeta xmlns:x="adobe:ns:meta/">
              <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
                <rdf:Description rdf:about="" pdf:Producer="pdfty &amp; friends">
                  <dc:title><rdf:Alt><rdf:li xml:lang="x-default">XMP Title</rdf:li></rdf:Alt></dc:title>
                  <dc:creator><rdf:Seq><rdf:li>Ada Lovelace</rdf:li></rdf:Seq></dc:creator>
                  <xmp:CreatorTool>pdfty</xmp:CreatorTool>
                </rdf:Description>
              </rdf:RDF>
            </x:xmpmeta>
        "#;
        let mut meta = Metadata { title: Some("Info Title".to_owned()), ..Metadata::default() };
        fill_from_xmp(xmp, &mut meta);
        assert_eq!(meta.title.as_deref(), Some("Info Title"));
        assert_eq!(meta.author.as_deref(), Some("Ada Lovelace"));
        assert_eq!(meta.creator.as_deref(), Some("pdfty"));
        assert_eq!(meta.producer.as_deref(), Some("pdfty & friends"));
    }
}
