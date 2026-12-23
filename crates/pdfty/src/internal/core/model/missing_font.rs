//! Fonts a file uses without embedding them, and the caller's source of
//! fonts to draw them with.

use std::fmt;

use bytes::Bytes;

// ========================================================================
// Data Structures
// ========================================================================

/// A font a file uses without embedding its program.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct MissingFont<'a> {
    /// The `/Flags` of its font descriptor, 0 without one.
    pub flags: i64,
    /// The `/ItalicAngle` of its font descriptor, 0 without one.
    pub italic_angle: f64,
    /// Its `/BaseFont`, such as `Arial,Bold`; empty when it has none.
    pub name: &'a str,
    /// The standard font pdfty draws it with when the source gives none.
    pub standard: StandardFont,
    /// The `/FontWeight` of its font descriptor, if it gives one.
    pub weight: Option<f64>,
}

/// One of the standard 14 fonts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StandardFont {
    /// `Courier`.
    Courier,
    /// `Courier-Bold`.
    CourierBold,
    /// `Courier-BoldOblique`.
    CourierBoldOblique,
    /// `Courier-Oblique`.
    CourierOblique,
    /// `Helvetica`.
    Helvetica,
    /// `Helvetica-Bold`.
    HelveticaBold,
    /// `Helvetica-BoldOblique`.
    HelveticaBoldOblique,
    /// `Helvetica-Oblique`.
    HelveticaOblique,
    /// `Symbol`.
    Symbol,
    /// `Times-Bold`.
    TimesBold,
    /// `Times-BoldItalic`.
    TimesBoldItalic,
    /// `Times-Italic`.
    TimesItalic,
    /// `Times-Roman`.
    TimesRoman,
    /// `ZapfDingbats`.
    ZapfDingbats,
}

// ========================================================================
// Traits
// ========================================================================

/// Fonts for the fonts a file does not embed, such as the system's or a
/// program's own, set with
/// [`OpenOptions::with_font_source`](crate::internal::core::store::OpenOptions::with_font_source).
/// Without one, or where it gives none, pdfty draws a missing font with
/// its own substitute for [`MissingFont::standard`].
pub trait FontSource: fmt::Debug + Send + Sync {
    /// The program to draw `font` with: TrueType, OpenType, bare CFF or
    /// Type 1 data. Its glyphs are stretched to the widths the file gives,
    /// as pdfty's own substitutes are.
    fn font(&self, font: &MissingFont<'_>) -> Option<Bytes>;
}

// ========================================================================
// MissingFont
// ========================================================================

impl<'a> MissingFont<'a> {
    /// The font named `name`, drawn with `standard` unless a source gives
    /// another, with no descriptor values; set the fields that differ.
    #[must_use]
    pub fn new(name: &'a str, standard: StandardFont) -> Self {
        Self { flags: 0, italic_angle: 0.0, name, standard, weight: None }
    }
}

// ========================================================================
// StandardFont
// ========================================================================

impl StandardFont {
    /// Its PostScript name, such as `Helvetica-Bold`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Courier => "Courier",
            Self::CourierBold => "Courier-Bold",
            Self::CourierBoldOblique => "Courier-BoldOblique",
            Self::CourierOblique => "Courier-Oblique",
            Self::Helvetica => "Helvetica",
            Self::HelveticaBold => "Helvetica-Bold",
            Self::HelveticaBoldOblique => "Helvetica-BoldOblique",
            Self::HelveticaOblique => "Helvetica-Oblique",
            Self::Symbol => "Symbol",
            Self::TimesBold => "Times-Bold",
            Self::TimesBoldItalic => "Times-BoldItalic",
            Self::TimesItalic => "Times-Italic",
            Self::TimesRoman => "Times-Roman",
            Self::ZapfDingbats => "ZapfDingbats",
        }
    }
}
