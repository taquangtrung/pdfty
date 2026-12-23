//! Text in a standard 14 font: not embedded, shown in a one-byte encoding.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::internal::content::font::data::WIN_ANSI;
use crate::internal::content::font::encoding::unicode_for_name;
use crate::internal::content::font::standard::{FontRequest, NameSays, substitute_widths};
use crate::internal::core::model::StandardFont;
use crate::internal::core::syntax::{Dictionary, Name, Object, PdfString, StringFormat};
use bytes::Bytes;

// ========================================================================
// Constants
// ========================================================================

/// The code shown for a character the font's encoding lacks: `?`.
const MISSING_CODE: u8 = b'?';

// ========================================================================
// Data Structures
// ========================================================================

/// A standard 14 font with its encoding and widths.
#[derive(Debug)]
pub(crate) struct StandardText {
    /// Each character's code: WinAnsi, or for Symbol and ZapfDingbats the
    /// code that is the character's own number below 256.
    codes: HashMap<char, u8>,
    font: StandardFont,
    /// Each code's advance, in ems.
    widths: Vec<Option<f32>>,
}

// ========================================================================
// StandardText
// ========================================================================

impl StandardText {
    pub(crate) fn new(font: StandardFont) -> Self {
        let name = font.name();
        let request = FontRequest {
            base_font: name,
            flags: 0,
            italic_angle: 0.0,
            name,
            name_says: NameSays::FamilyAndStyle,
            weight: None,
        };
        let (codes, widths) = if is_symbolic(font) {
            let codes = (0..=u8::MAX).map(|code| (char::from(code), code)).collect();
            (codes, substitute_widths(&request, None))
        } else {
            let names = WIN_ANSI.iter().map(|name| name.map(Cow::Borrowed)).collect();
            let codes = WIN_ANSI
                .iter()
                .zip(0..=u8::MAX)
                .filter_map(|(name, code)| Some((char::from_u32(unicode_for_name(name.as_ref()?)?)?, code)))
                .collect();
            (codes, substitute_widths(&request, Some(&names)))
        };
        Self { codes, font, widths }
    }

    /// The string that shows `text`; a character the encoding lacks shows
    /// as `?`.
    pub(crate) fn encode(&self, text: &str) -> PdfString {
        let codes: Vec<u8> = text.chars().map(|ch| self.code(ch)).collect();
        PdfString { bytes: Bytes::from(codes), format: StringFormat::Hexadecimal }
    }

    /// The advance of `text`, in ems.
    pub(crate) fn width(&self, text: &str) -> f32 {
        text.chars().map(|ch| self.widths[usize::from(self.code(ch))].unwrap_or(0.0)).sum()
    }

    /// The font dictionary: the standard font by name, with WinAnsiEncoding
    /// for the Latin faces.
    pub(crate) fn dictionary(&self) -> Dictionary {
        let mut dict = Dictionary::from_iter([
            (Name::from(b"Type"), Object::Name(Name::from(b"Font"))),
            (Name::from(b"Subtype"), Object::Name(Name::from(b"Type1"))),
            (Name::from(b"BaseFont"), Object::Name(Name::from(self.font.name().as_bytes()))),
        ]);
        if !is_symbolic(self.font) {
            dict.insert(b"Encoding", Name::from(b"WinAnsiEncoding"));
        }
        dict
    }

    fn code(&self, ch: char) -> u8 {
        self.codes.get(&ch).copied().unwrap_or(MISSING_CODE)
    }
}

// ========================================================================
// Helpers
// ========================================================================

/// Whether `font` has its own encoding rather than WinAnsi.
fn is_symbolic(font: StandardFont) -> bool {
    matches!(font, StandardFont::Symbol | StandardFont::ZapfDingbats)
}
