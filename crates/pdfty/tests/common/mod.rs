//! Builds small PDF files with correct offsets for the tests.

use bytes::Bytes;

/// A file with `objects` numbered from 1, a classic xref table, and
/// `trailer` as the trailer's keys.
pub fn build_pdf(objects: &[&str], trailer: &str) -> Bytes {
    let mut file = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(file.len());
        file.extend(format!("{} 0 obj\n{body}\nendobj\n", index + 1).bytes());
    }
    let startxref = file.len();
    file.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        file.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    file.extend(format!("trailer\n<</Size {} {trailer}>>\nstartxref\n{startxref}\n%%EOF\n", objects.len() + 1).bytes());
    Bytes::from(file)
}

/// A catalog, a page tree and two pages, the second rotated and with its
/// own media box.
pub fn two_page_pdf() -> Bytes {
    build_pdf(
        &[
            "<</Type /Catalog /Pages 2 0 R>>",
            "<</Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 595 842] /Rotate 90>>",
            "<</Type /Page /Parent 2 0 R /Contents 5 0 R>>",
            "<</Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Rotate -90>>",
            "<</Length 6 0 R>>\nstream\nBT ET\nendstream",
            "5",
        ],
        "/Root 1 0 R",
    )
}
