//! Content stream operators: one type, read and written.
//!
//! [`Op`] has a variant for every operator of ISO 32000-2, Annex A, with
//! its operands typed. [`OpReader`] reads a decoded content stream into
//! operators and [`write_ops`] writes them back. Reading is lenient: an
//! operator it does not know, or whose operands do not fit, is kept as
//! [`Op::Unknown`] with the operands as written, so reading a stream and
//! writing it back keeps everything it held.

mod parse;
mod write;

use crate::internal::core::syntax::{Dictionary, Name, Object, PdfString};
use bytes::Bytes;

pub use crate::internal::content::ops::parse::OpReader;
pub use crate::internal::content::ops::write::{write_op, write_ops};

// ========================================================================
// Data Structures
// ========================================================================

/// One content stream operator with its operands.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// `re`: append a rectangle to the path.
    AppendRectangle(Rectangle),
    /// `BX`: begin a section where unknown operators are not errors.
    BeginCompatibility,
    /// `BMC`: begin marked content with a tag.
    BeginMarkedContent(Name),
    /// `BDC`: begin marked content with a tag and properties.
    BeginMarkedContentWithProperties(MarkedContentProperties),
    /// `BT`: begin a text object.
    BeginText,
    /// `W*`: intersect the clip with the path, even-odd rule.
    ClipEvenOdd,
    /// `W`: intersect the clip with the path, nonzero rule.
    ClipNonZero,
    /// `b*`: close, fill (even-odd) and stroke the path.
    CloseFillStrokeEvenOdd,
    /// `b`: close, fill (nonzero) and stroke the path.
    CloseFillStrokeNonZero,
    /// `h`: close the current subpath.
    ClosePath,
    /// `s`: close and stroke the path.
    CloseStroke,
    /// `cm`: concatenate a matrix to the current transformation matrix.
    ConcatMatrix(Transform),
    /// `c`: append a cubic Bézier curve.
    CurveTo(Curve),
    /// `y`: append a curve whose second control point is its end point.
    CurveToEndReplicated(ShortCurve),
    /// `v`: append a curve whose first control point is the current point.
    CurveToStartReplicated(ShortCurve),
    /// `EX`: end a compatibility section.
    EndCompatibility,
    /// `EMC`: end marked content.
    EndMarkedContent,
    /// `n`: end the path without painting it.
    EndPath,
    /// `ET`: end a text object.
    EndText,
    /// `f*`: fill the path, even-odd rule.
    FillEvenOdd,
    /// `f`: fill the path, nonzero rule.
    FillNonZero,
    /// `F`: the same as `f`, from PDF 1.0; kept so it is written back as read.
    FillNonZeroLegacy,
    /// `B*`: fill (even-odd) and stroke the path.
    FillStrokeEvenOdd,
    /// `B`: fill (nonzero) and stroke the path.
    FillStrokeNonZero,
    /// `BI` to `EI`: an image written inline.
    InlineImage(InlineImage),
    /// `Do`: draw the named XObject.
    InvokeXObject(Name),
    /// `l`: append a straight line.
    LineTo(Point),
    /// `MP`: mark a point with a tag.
    MarkPoint(Name),
    /// `DP`: mark a point with a tag and properties.
    MarkPointWithProperties(MarkedContentProperties),
    /// `Td`: move to the start of the next line, offset from this one.
    MoveText(Point),
    /// `TD`: as `Td`, also setting the leading to minus the offset's y.
    MoveTextSetLeading(Point),
    /// `m`: begin a new subpath.
    MoveTo(Point),
    /// `T*`: move to the start of the next line.
    NextLine,
    /// `'`: move to the next line and show text.
    NextLineShowText(PdfString),
    /// `"`: set word and character spacing, move to the next line, show text.
    NextLineShowTextSpaced(SpacedText),
    /// `sh`: paint the named shading over the clip.
    PaintShading(Name),
    /// `Q`: restore the graphics state.
    RestoreState,
    /// `q`: save the graphics state.
    SaveState,
    /// `Tc`: set the character spacing.
    SetCharSpacing(f32),
    /// `ri`: set the color rendering intent.
    SetColorRenderingIntent(Name),
    /// `d`: set the line dash pattern.
    SetDash(DashPattern),
    /// `k`: set the fill color in DeviceCMYK.
    SetFillCmyk([f32; 4]),
    /// `sc`: set the fill color in the current color space.
    SetFillColor(Vec<f32>),
    /// `scn`: as `sc`, for any color space, patterns included.
    SetFillColorN(PatternColor),
    /// `cs`: set the fill color space.
    SetFillColorSpace(Name),
    /// `g`: set the fill color in DeviceGray.
    SetFillGray(f32),
    /// `rg`: set the fill color in DeviceRGB.
    SetFillRgb([f32; 3]),
    /// `i`: set the flatness tolerance.
    SetFlatness(f32),
    /// `Tf`: set the font and size.
    SetFont(FontSelection),
    /// `d0`: set a Type 3 glyph's width.
    SetGlyphWidth(Point),
    /// `d1`: set a Type 3 glyph's width and bounding box, for an uncolored glyph.
    SetGlyphWidthAndBox(GlyphMetrics),
    /// `gs`: apply the named graphics state parameter dictionary.
    SetGraphicsState(Name),
    /// `Tz`: set the horizontal scaling, in percent.
    SetHorizontalScaling(f32),
    /// `TL`: set the leading.
    SetLeading(f32),
    /// `J`: set the line cap style.
    SetLineCap(i32),
    /// `j`: set the line join style.
    SetLineJoin(i32),
    /// `w`: set the line width.
    SetLineWidth(f32),
    /// `M`: set the miter limit.
    SetMiterLimit(f32),
    /// `K`: set the stroke color in DeviceCMYK.
    SetStrokeCmyk([f32; 4]),
    /// `SC`: set the stroke color in the current color space.
    SetStrokeColor(Vec<f32>),
    /// `SCN`: as `SC`, for any color space, patterns included.
    SetStrokeColorN(PatternColor),
    /// `CS`: set the stroke color space.
    SetStrokeColorSpace(Name),
    /// `G`: set the stroke color in DeviceGray.
    SetStrokeGray(f32),
    /// `RG`: set the stroke color in DeviceRGB.
    SetStrokeRgb([f32; 3]),
    /// `Tm`: set the text matrix and the text line matrix.
    SetTextMatrix(Transform),
    /// `Tr`: set the text rendering mode.
    SetTextRenderingMode(i32),
    /// `Ts`: set the text rise.
    SetTextRise(f32),
    /// `Tw`: set the word spacing.
    SetWordSpacing(f32),
    /// `Tj`: show text.
    ShowText(PdfString),
    /// `TJ`: show text with position adjustments between the pieces.
    ShowTextAdjusted(Vec<TextPiece>),
    /// `S`: stroke the path.
    Stroke,
    /// An operator not in the standard, or a standard one whose operands do
    /// not fit it, kept as written.
    Unknown(UnknownOp),
}

/// The operands of `c`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    /// The first control point.
    pub control1: Point,
    /// The second control point.
    pub control2: Point,
    /// The end point.
    pub end: Point,
}

/// The operands of `d`.
#[derive(Clone, Debug, PartialEq)]
pub struct DashPattern {
    /// Lengths of dashes and gaps, alternating; empty for a solid line.
    pub array: Vec<f32>,
    /// How far into the pattern the line starts.
    pub phase: f32,
}

/// The operands of `Tf`.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSelection {
    /// The font's name in the resources' `/Font` dictionary.
    pub name: Name,
    /// The font size, in text space units.
    pub size: f32,
}

/// The operands of `d1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphMetrics {
    /// The glyph's bounding box: lower-left x and y, upper-right x and y.
    pub bbox: [f32; 4],
    /// The glyph's advance, in glyph space.
    pub width: Point,
}

/// An inline image: its dictionary, with abbreviated keys as written, and
/// its encoded data.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineImage {
    /// The encoded image data.
    pub data: Bytes,
    /// The entries between `BI` and `ID`.
    pub dict: Dictionary,
}

/// The operands of `BDC` and `DP`.
#[derive(Clone, Debug, PartialEq)]
pub struct MarkedContentProperties {
    /// A dictionary, or the name of one in the resources' `/Properties`.
    pub properties: Object,
    /// The marked content tag.
    pub tag: Name,
}

/// The operands of `scn` and `SCN`.
#[derive(Clone, Debug, PartialEq)]
pub struct PatternColor {
    /// The color components.
    pub components: Vec<f32>,
    /// The pattern's name in the resources, for a Pattern color space.
    pub pattern: Option<Name>,
}

/// A point in user space.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    /// The horizontal coordinate; for a rectangle, its left edge.
    pub x: f32,
    /// The vertical coordinate; for a rectangle, its bottom edge.
    pub y: f32,
}

/// The operands of `re`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rectangle {
    /// The height.
    pub height: f32,
    /// The width.
    pub width: f32,
    /// The horizontal coordinate; for a rectangle, its left edge.
    pub x: f32,
    /// The vertical coordinate; for a rectangle, its bottom edge.
    pub y: f32,
}

/// The operands of `v` and `y`: the control point written and the end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShortCurve {
    /// The control point written.
    pub control: Point,
    /// The end point.
    pub end: Point,
}

/// The operands of `"`.
#[derive(Clone, Debug, PartialEq)]
pub struct SpacedText {
    /// The character spacing to set.
    pub char_spacing: f32,
    /// The text to show.
    pub text: PdfString,
    /// The word spacing to set.
    pub word_spacing: f32,
}

/// One element of a `TJ` array.
#[derive(Clone, Debug, PartialEq)]
pub enum TextPiece {
    /// Moves the next glyph left by this many thousandths of the font size.
    Adjustment(f32),
    /// Text to show.
    Text(PdfString),
}

/// A matrix `[a b c d e f]`, as `cm` and `Tm` write it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// The horizontal scale.
    pub a: f32,
    /// The first shear.
    pub b: f32,
    /// The second shear.
    pub c: f32,
    /// The vertical scale.
    pub d: f32,
    /// The horizontal translation.
    pub e: f32,
    /// The vertical translation.
    pub f: f32,
}

/// An operator kept as written.
#[derive(Clone, Debug, PartialEq)]
pub struct UnknownOp {
    /// The operator, such as `BX` or a misspelled `Tj`.
    pub name: Vec<u8>,
    /// The operands, as read.
    pub operands: Vec<Object>,
}

// ========================================================================
// Transform
// ========================================================================

impl Transform {
    /// The matrix that changes nothing.
    pub const IDENTITY: Self = Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    /// The matrix that applies `self`, then `then`; `cm` sets the current
    /// matrix to `m.then(ctm)`.
    #[must_use]
    pub fn then(self, then: Self) -> Self {
        Self {
            a: self.a * then.a + self.b * then.c,
            b: self.a * then.b + self.b * then.d,
            c: self.c * then.a + self.d * then.c,
            d: self.c * then.b + self.d * then.d,
            e: self.e * then.a + self.f * then.c + then.e,
            f: self.e * then.b + self.f * then.d + then.f,
        }
    }

    /// Maps a point through the matrix.
    #[must_use]
    pub fn apply(self, point: Point) -> Point {
        Point { x: self.a * point.x + self.c * point.y + self.e, y: self.b * point.x + self.d * point.y + self.f }
    }

    /// The matrix that undoes this one, or `None` if it is singular.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        let determinant = self.a * self.d - self.b * self.c;
        if determinant == 0.0 || !determinant.is_finite() {
            return None;
        }
        let (a, b, c, d) = (self.d / determinant, -self.b / determinant, -self.c / determinant, self.a / determinant);
        Some(Self { a, b, c, d, e: -(self.e * a + self.f * c), f: -(self.e * b + self.f * d) })
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use proptest::prelude::*;

    use super::*;

    /// Tokens that, joined at random, exercise every operand shape.
    const TOKENS: &[&str] = &[
        "0",
        "1",
        "-2.5",
        ".5",
        "1e5",
        "99999999999999999999",
        "/F1",
        "/P0",
        "(a)",
        "(b\\)c)",
        "<0a1>",
        "[",
        "]",
        "<<",
        ">>",
        "true",
        "null",
        "%c\n",
        "Tj",
        "TJ",
        "'",
        "\"",
        "re",
        "cm",
        "Tm",
        "Tf",
        "scn",
        "SC",
        "d",
        "q",
        "Q",
        "BDC",
        "EMC",
        "Do",
        "d1",
        "J",
        "zz",
        "BI",
        "ID",
        "EI",
        "W*",
    ];

    fn read(data: &[u8]) -> Vec<Op> {
        OpReader::new(data, &Limits::default()).filter_map(Result::ok).collect()
    }

    #[test]
    fn test_inverse_undoes_the_matrix() {
        let m = Transform { a: 2.0, b: 1.0, c: -1.0, d: 3.0, e: 5.0, f: -7.0 };
        let point = Point { x: 4.0, y: -2.0 };
        let back = m.inverse().unwrap().apply(m.apply(point));
        assert!((back.x - point.x).abs() < 1e-5 && (back.y - point.y).abs() < 1e-5, "{back:?}");
        assert!(Transform { a: 1.0, b: 2.0, c: 2.0, d: 4.0, e: 0.0, f: 0.0 }.inverse().is_none());
    }

    #[test]
    fn test_operator_takes_its_last_operands() {
        let ops = read(b"9 9 1 2 3 4 re 5 Tc");
        let rect = Rectangle { height: 4.0, width: 3.0, x: 1.0, y: 2.0 };
        assert_eq!(ops, [Op::AppendRectangle(rect), Op::SetCharSpacing(5.0)]);
    }

    #[test]
    fn test_mistyped_operands_are_kept_as_unknown() {
        let ops = read(b"/F1 (x) Tf");
        let Op::Unknown(unknown) = &ops[0] else { panic!("{ops:?}") };
        assert_eq!(unknown.name, b"Tf");
        assert_eq!(unknown.operands.len(), 2);
        assert_eq!(write_ops(&ops), b"/F1 (x) Tf\n");
    }

    #[test]
    fn test_pattern_color_and_adjusted_text() {
        let ops = read(b"0.5 /P0 scn [(a) -120 (b)] TJ");
        let color = PatternColor { components: vec![0.5], pattern: Some(Name::from(b"P0")) };
        assert_eq!(ops[0], Op::SetFillColorN(color));
        let Op::ShowTextAdjusted(pieces) = &ops[1] else { panic!("{ops:?}") };
        assert_eq!(pieces[1], TextPiece::Adjustment(-120.0));
    }

    #[test]
    fn test_inline_image_round_trips() {
        let source = b"q BI /W 4 /H 1 /BPC 8 /CS /G ID \xffEI\x00 EI Q";
        let ops = read(source);
        assert_eq!(ops.len(), 3);
        assert_eq!(read(&write_ops(&ops)), ops);
    }

    #[test]
    fn test_inline_image_shorter_than_its_size_round_trips_with_its_length() {
        // Two bytes where the size says eight. Written with one line end
        // between operators, the eight bytes after `ID` end just before
        // the second `EI`, which the reader would trust without `/L`.
        let source = b"BI /W 8 /H 1 /CS /G /BPC 8 ID ab\rEI\r\r\rQ\r\r\rEI Q";
        let ops = read(source);
        let Op::InlineImage(image) = &ops[0] else { panic!("{ops:?}") };
        assert_eq!(&image.data[..], b"ab");
        let reread = read(&write_ops(&ops));
        let Op::InlineImage(reread_image) = &reread[0] else { panic!("{reread:?}") };
        assert_eq!(reread_image.data, image.data);
        assert_eq!(reread.len(), ops.len());
    }

    #[test]
    fn test_number_past_f32_range_reads_as_the_largest_finite_one() {
        // Too large for f32, which content numbers are kept as.
        let ops =
            read(b"8888888888888888888888888888888888888880 0 0 rg -8888888888888888888888888888888888888880 0 0 RG");
        assert_eq!(ops[0], Op::SetFillRgb([f32::MAX, 0.0, 0.0]));
        assert_eq!(ops[1], Op::SetStrokeRgb([f32::MIN, 0.0, 0.0]));
        assert_eq!(read(&write_ops(&ops)), ops);
    }

    proptest! {
        #[test]
        fn test_reading_never_panics(data in prop::collection::vec(any::<u8>(), 0..512)) {
            let _ = read(&data);
        }

        #[test]
        fn test_written_ops_read_back_the_same(tokens in prop::collection::vec(prop::sample::select(TOKENS), 0..48)) {
            let ops = read(tokens.join(" ").as_bytes());
            prop_assert_eq!(read(&write_ops(&ops)), ops);
        }
    }
}
