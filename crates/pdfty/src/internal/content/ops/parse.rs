//! Reading operators from a decoded content stream.

use crate::internal::core::error::Result;
use crate::internal::core::limits::Limits;
use crate::internal::core::syntax::content::{ContentLexer, ContentToken};
use crate::internal::core::syntax::{Name, Object, PdfString};
use bytes::Bytes;

use crate::internal::content::ops::{
    Curve, DashPattern, FontSelection, GlyphMetrics, InlineImage, MarkedContentProperties, Op, PatternColor, Point,
    Rectangle, ShortCurve, SpacedText, TextPiece, Transform, UnknownOp,
};

// ========================================================================
// Constants
// ========================================================================

/// No operator takes more operands than a DeviceN color with its pattern;
/// a stream that piles up more without an operator keeps only the newest.
const MAX_OPERANDS: usize = 128;

// ========================================================================
// Data Structures
// ========================================================================

/// Reads the operators of a decoded content stream, one at a time.
///
/// A token that cannot be read is returned as an error and reading goes on
/// after it, so a caller that only warns gets every operator that can be
/// read.
#[derive(Clone, Debug)]
pub struct OpReader<'a> {
    lexer: ContentLexer<'a>,
    operands: Vec<Object>,
}

// ========================================================================
// OpReader
// ========================================================================

impl<'a> OpReader<'a> {
    /// A reader over a whole decoded content stream.
    #[must_use]
    pub fn new(data: &'a [u8], limits: &Limits) -> Self {
        Self { lexer: ContentLexer::new(data, limits), operands: Vec::new() }
    }

    /// The byte offset of the next token in the stream.
    #[must_use]
    pub fn offset(&self) -> usize {
        self.lexer.offset()
    }
}

impl Iterator for OpReader<'_> {
    type Item = Result<Op>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match self.lexer.next()? {
                Err(error) => return Some(Err(error)),
                Ok(ContentToken::Operand(operand)) => {
                    if self.operands.len() == MAX_OPERANDS {
                        self.operands.drain(..MAX_OPERANDS / 2);
                    }
                    self.operands.push(operand);
                }
                Ok(ContentToken::InlineImage(image)) => {
                    self.operands.clear();
                    let image = InlineImage { data: Bytes::copy_from_slice(image.data), dict: image.dict };
                    return Some(Ok(Op::InlineImage(image)));
                }
                Ok(ContentToken::Operator(name)) => {
                    let operands = std::mem::take(&mut self.operands);
                    return Some(Ok(build_op(name, operands)));
                }
            }
        }
    }
}

// ========================================================================
// Operators
// ========================================================================

/// The operator `name` with `operands`, or [`Op::Unknown`] if it is not a
/// standard operator or the operands do not fit it. Extra operands before
/// the ones an operator takes are ignored, as other readers do.
fn build_op(name: &[u8], operands: Vec<Object>) -> Op {
    let typed = {
        let args = Operands(&operands);
        typed_op(name, &args)
    };
    typed.unwrap_or_else(|| Op::Unknown(UnknownOp { name: name.to_vec(), operands }))
}

fn typed_op(name: &[u8], args: &Operands<'_>) -> Option<Op> {
    Some(match name {
        // General graphics state.
        b"w" => Op::SetLineWidth(args.number(0, 1)?),
        b"J" => Op::SetLineCap(args.integer(0, 1)?),
        b"j" => Op::SetLineJoin(args.integer(0, 1)?),
        b"M" => Op::SetMiterLimit(args.number(0, 1)?),
        b"d" => Op::SetDash(DashPattern { array: args.numbers_array(0, 2)?, phase: args.number(1, 2)? }),
        b"ri" => Op::SetColorRenderingIntent(args.name(0, 1)?),
        b"i" => Op::SetFlatness(args.number(0, 1)?),
        b"gs" => Op::SetGraphicsState(args.name(0, 1)?),
        // Special graphics state.
        b"q" => Op::SaveState,
        b"Q" => Op::RestoreState,
        b"cm" => Op::ConcatMatrix(args.transform()?),
        // Path construction.
        b"m" => Op::MoveTo(args.point(0, 2)?),
        b"l" => Op::LineTo(args.point(0, 2)?),
        b"c" => Op::CurveTo(Curve { control1: args.point(0, 6)?, control2: args.point(2, 6)?, end: args.point(4, 6)? }),
        b"v" => Op::CurveToStartReplicated(ShortCurve { control: args.point(0, 4)?, end: args.point(2, 4)? }),
        b"y" => Op::CurveToEndReplicated(ShortCurve { control: args.point(0, 4)?, end: args.point(2, 4)? }),
        b"h" => Op::ClosePath,
        b"re" => Op::AppendRectangle(Rectangle {
            height: args.number(3, 4)?,
            width: args.number(2, 4)?,
            x: args.number(0, 4)?,
            y: args.number(1, 4)?,
        }),
        // Path painting.
        b"S" => Op::Stroke,
        b"s" => Op::CloseStroke,
        b"f" => Op::FillNonZero,
        b"F" => Op::FillNonZeroLegacy,
        b"f*" => Op::FillEvenOdd,
        b"B" => Op::FillStrokeNonZero,
        b"B*" => Op::FillStrokeEvenOdd,
        b"b" => Op::CloseFillStrokeNonZero,
        b"b*" => Op::CloseFillStrokeEvenOdd,
        b"n" => Op::EndPath,
        // Clipping.
        b"W" => Op::ClipNonZero,
        b"W*" => Op::ClipEvenOdd,
        // Text objects and state.
        b"BT" => Op::BeginText,
        b"ET" => Op::EndText,
        b"Tc" => Op::SetCharSpacing(args.number(0, 1)?),
        b"Tw" => Op::SetWordSpacing(args.number(0, 1)?),
        b"Tz" => Op::SetHorizontalScaling(args.number(0, 1)?),
        b"TL" => Op::SetLeading(args.number(0, 1)?),
        b"Tf" => Op::SetFont(FontSelection { name: args.name(0, 2)?, size: args.number(1, 2)? }),
        b"Tr" => Op::SetTextRenderingMode(args.integer(0, 1)?),
        b"Ts" => Op::SetTextRise(args.number(0, 1)?),
        // Text positioning.
        b"Td" => Op::MoveText(args.point(0, 2)?),
        b"TD" => Op::MoveTextSetLeading(args.point(0, 2)?),
        b"Tm" => Op::SetTextMatrix(args.transform()?),
        b"T*" => Op::NextLine,
        // Text showing.
        b"Tj" => Op::ShowText(args.string(0, 1)?),
        b"'" => Op::NextLineShowText(args.string(0, 1)?),
        b"\"" => Op::NextLineShowTextSpaced(SpacedText {
            char_spacing: args.number(1, 3)?,
            text: args.string(2, 3)?,
            word_spacing: args.number(0, 3)?,
        }),
        b"TJ" => Op::ShowTextAdjusted(args.text_pieces()?),
        // Type 3 fonts.
        b"d0" => Op::SetGlyphWidth(args.point(0, 2)?),
        b"d1" => Op::SetGlyphWidthAndBox(GlyphMetrics {
            bbox: [args.number(2, 6)?, args.number(3, 6)?, args.number(4, 6)?, args.number(5, 6)?],
            width: args.point(0, 6)?,
        }),
        // Color.
        b"CS" => Op::SetStrokeColorSpace(args.name(0, 1)?),
        b"cs" => Op::SetFillColorSpace(args.name(0, 1)?),
        b"SC" => Op::SetStrokeColor(args.all_numbers()?),
        b"sc" => Op::SetFillColor(args.all_numbers()?),
        b"SCN" => Op::SetStrokeColorN(args.pattern_color()?),
        b"scn" => Op::SetFillColorN(args.pattern_color()?),
        b"G" => Op::SetStrokeGray(args.number(0, 1)?),
        b"g" => Op::SetFillGray(args.number(0, 1)?),
        b"RG" => Op::SetStrokeRgb([args.number(0, 3)?, args.number(1, 3)?, args.number(2, 3)?]),
        b"rg" => Op::SetFillRgb([args.number(0, 3)?, args.number(1, 3)?, args.number(2, 3)?]),
        b"K" => Op::SetStrokeCmyk([args.number(0, 4)?, args.number(1, 4)?, args.number(2, 4)?, args.number(3, 4)?]),
        b"k" => Op::SetFillCmyk([args.number(0, 4)?, args.number(1, 4)?, args.number(2, 4)?, args.number(3, 4)?]),
        // Shading, XObjects, marked content, compatibility.
        b"sh" => Op::PaintShading(args.name(0, 1)?),
        b"Do" => Op::InvokeXObject(args.name(0, 1)?),
        b"MP" => Op::MarkPoint(args.name(0, 1)?),
        b"DP" => Op::MarkPointWithProperties(args.marked_properties()?),
        b"BMC" => Op::BeginMarkedContent(args.name(0, 1)?),
        b"BDC" => Op::BeginMarkedContentWithProperties(args.marked_properties()?),
        b"EMC" => Op::EndMarkedContent,
        b"BX" => Op::BeginCompatibility,
        b"EX" => Op::EndCompatibility,
        _ => return None,
    })
}

// ========================================================================
// Operands
// ========================================================================

/// The operands before an operator, read from the end: an operator that
/// takes `count` operands uses the last `count`.
struct Operands<'a>(&'a [Object]);

impl Operands<'_> {
    /// Operand `index` of the last `count`.
    fn get(&self, index: usize, count: usize) -> Option<&Object> {
        let start = self.0.len().checked_sub(count)?;
        self.0.get(start + index)
    }

    fn number(&self, index: usize, count: usize) -> Option<f32> {
        as_number(self.get(index, count)?)
    }

    /// An integer operand; a real is rounded, as some writers emit `0.0`.
    fn integer(&self, index: usize, count: usize) -> Option<i32> {
        match self.get(index, count)? {
            Object::Integer(value) => i32::try_from(*value).ok(),
            #[expect(clippy::cast_possible_truncation, reason = "rounded and range-checked")]
            Object::Real(value) if value.is_finite() && value.abs() < f64::from(i32::MAX) => Some(value.round() as i32),
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Dictionary(_)
            | Object::Name(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::Stream(_)
            | Object::String(_) => None,
        }
    }

    fn name(&self, index: usize, count: usize) -> Option<Name> {
        match self.get(index, count)? {
            Object::Name(name) => Some(name.clone()),
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Dictionary(_)
            | Object::Integer(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::Stream(_)
            | Object::String(_) => None,
        }
    }

    fn string(&self, index: usize, count: usize) -> Option<PdfString> {
        match self.get(index, count)? {
            Object::String(string) => Some(string.clone()),
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Dictionary(_)
            | Object::Integer(_)
            | Object::Name(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::Stream(_) => None,
        }
    }

    fn point(&self, index: usize, count: usize) -> Option<Point> {
        Some(Point { x: self.number(index, count)?, y: self.number(index + 1, count)? })
    }

    fn transform(&self) -> Option<Transform> {
        Some(Transform {
            a: self.number(0, 6)?,
            b: self.number(1, 6)?,
            c: self.number(2, 6)?,
            d: self.number(3, 6)?,
            e: self.number(4, 6)?,
            f: self.number(5, 6)?,
        })
    }

    fn numbers_array(&self, index: usize, count: usize) -> Option<Vec<f32>> {
        self.get(index, count)?.as_array().ok()?.iter().map(as_number).collect()
    }

    /// Every operand, all of which must be numbers, as `sc` takes.
    fn all_numbers(&self) -> Option<Vec<f32>> {
        self.0.iter().map(as_number).collect()
    }

    /// Numbers, then the pattern's name if the last operand is a name.
    fn pattern_color(&self) -> Option<PatternColor> {
        let (pattern, numbers) = match self.0.split_last() {
            Some((Object::Name(name), rest)) => (Some(name.clone()), rest),
            Some(_) | None => (None, self.0),
        };
        let components = numbers.iter().map(as_number).collect::<Option<_>>()?;
        Some(PatternColor { components, pattern })
    }

    fn text_pieces(&self) -> Option<Vec<TextPiece>> {
        let items = self.get(0, 1)?.as_array().ok()?;
        items
            .iter()
            .map(|item| match item {
                Object::String(text) => Some(TextPiece::Text(text.clone())),
                other => as_number(other).map(TextPiece::Adjustment),
            })
            .collect()
    }

    fn marked_properties(&self) -> Option<MarkedContentProperties> {
        let properties = self.get(1, 2)?;
        let fits = matches!(properties, Object::Dictionary(_) | Object::Name(_));
        fits.then(|| Some(MarkedContentProperties { properties: properties.clone(), tag: self.name(0, 2)? })).flatten()
    }
}

fn as_number(object: &Object) -> Option<f32> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "content coordinates are f32")]
    match object {
        Object::Integer(value) => Some(*value as f32),
        Object::Real(value) => {
            let value = *value as f32;
            // A real past f32's range reads as the largest finite one of its
            // sign, as the lexer does for f64: no text writes an infinity,
            // and a drawing sees both as one.
            Some(if value.is_infinite() { f32::MAX.copysign(value) } else { value })
        }
        Object::Array(_)
        | Object::Boolean(_)
        | Object::Dictionary(_)
        | Object::Name(_)
        | Object::Null
        | Object::Reference(_)
        | Object::Stream(_)
        | Object::String(_) => None,
    }
}
