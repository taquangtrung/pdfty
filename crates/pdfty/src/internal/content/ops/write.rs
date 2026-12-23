//! Writing operators back as content stream bytes.

use crate::internal::core::syntax::content::needs_stated_length;
use crate::internal::core::syntax::{Name, Object, PdfString};
use crate::internal::core::write::write_object;

use crate::internal::content::ops::{Op, PatternColor, Point, TextPiece, Transform};

// ========================================================================
// Writing
// ========================================================================

/// The operators as a content stream, one per line.
#[must_use]
pub fn write_ops(ops: &[Op]) -> Vec<u8> {
    let mut out = Vec::new();
    for op in ops {
        write_op(&mut out, op);
        out.push(b'\n');
    }
    out
}

/// Appends one operator with its operands, without a line end.
pub fn write_op(out: &mut Vec<u8>, op: &Op) {
    let operator = write_operands(out, op);
    out.extend_from_slice(operator);
}

/// Appends the operands of `op`, each followed by a space, and returns the
/// operator's name.
#[expect(clippy::too_many_lines, reason = "one arm per operator")]
fn write_operands<'a>(out: &mut Vec<u8>, op: &'a Op) -> &'a [u8] {
    match op {
        Op::AppendRectangle(rect) => {
            numbers(out, &[rect.x, rect.y, rect.width, rect.height]);
            b"re"
        }
        Op::BeginCompatibility => b"BX",
        Op::BeginMarkedContent(tag) => {
            name(out, tag);
            b"BMC"
        }
        Op::BeginMarkedContentWithProperties(marked) => {
            name(out, &marked.tag);
            object(out, &marked.properties);
            out.push(b' ');
            b"BDC"
        }
        Op::BeginText => b"BT",
        Op::ClipEvenOdd => b"W*",
        Op::ClipNonZero => b"W",
        Op::CloseFillStrokeEvenOdd => b"b*",
        Op::CloseFillStrokeNonZero => b"b",
        Op::ClosePath => b"h",
        Op::CloseStroke => b"s",
        Op::ConcatMatrix(matrix) => {
            transform(out, matrix);
            b"cm"
        }
        Op::CurveTo(curve) => {
            points(out, &[curve.control1, curve.control2, curve.end]);
            b"c"
        }
        Op::CurveToEndReplicated(curve) => {
            points(out, &[curve.control, curve.end]);
            b"y"
        }
        Op::CurveToStartReplicated(curve) => {
            points(out, &[curve.control, curve.end]);
            b"v"
        }
        Op::EndCompatibility => b"EX",
        Op::EndMarkedContent => b"EMC",
        Op::EndPath => b"n",
        Op::EndText => b"ET",
        Op::FillEvenOdd => b"f*",
        Op::FillNonZero => b"f",
        Op::FillNonZeroLegacy => b"F",
        Op::FillStrokeEvenOdd => b"B*",
        Op::FillStrokeNonZero => b"B",
        Op::InlineImage(image) => {
            out.extend_from_slice(b"BI");
            // Data a reader could end in the wrong place is written with its
            // length, in place of any length the dictionary stated.
            let stated_length = needs_stated_length(&image.dict, &image.data).then(|| image.data.len());
            let is_length = |key: &Name| matches!(key.as_bytes(), b"L" | b"Length");
            for (key, value) in image.dict.iter().filter(|(key, _)| stated_length.is_none() || !is_length(key)) {
                out.push(b' ');
                object(out, &Object::Name(key.clone()));
                out.push(b' ');
                object(out, value);
            }
            if let Some(length) = stated_length {
                out.extend_from_slice(b" /L ");
                out.extend_from_slice(length.to_string().as_bytes());
            }
            out.extend_from_slice(b" ID ");
            out.extend_from_slice(&image.data);
            out.push(b'\n');
            b"EI"
        }
        Op::InvokeXObject(xobject) => {
            name(out, xobject);
            b"Do"
        }
        Op::LineTo(point) => {
            points(out, &[*point]);
            b"l"
        }
        Op::MarkPoint(tag) => {
            name(out, tag);
            b"MP"
        }
        Op::MarkPointWithProperties(marked) => {
            name(out, &marked.tag);
            object(out, &marked.properties);
            out.push(b' ');
            b"DP"
        }
        Op::MoveText(offset) => {
            points(out, &[*offset]);
            b"Td"
        }
        Op::MoveTextSetLeading(offset) => {
            points(out, &[*offset]);
            b"TD"
        }
        Op::MoveTo(point) => {
            points(out, &[*point]);
            b"m"
        }
        Op::NextLine => b"T*",
        Op::NextLineShowText(text) => {
            string(out, text);
            b"'"
        }
        Op::NextLineShowTextSpaced(spaced) => {
            numbers(out, &[spaced.word_spacing, spaced.char_spacing]);
            string(out, &spaced.text);
            b"\""
        }
        Op::PaintShading(shading) => {
            name(out, shading);
            b"sh"
        }
        Op::RestoreState => b"Q",
        Op::SaveState => b"q",
        Op::SetCharSpacing(value) => {
            numbers(out, &[*value]);
            b"Tc"
        }
        Op::SetColorRenderingIntent(intent) => {
            name(out, intent);
            b"ri"
        }
        Op::SetDash(dash) => {
            out.push(b'[');
            for (index, length) in dash.array.iter().enumerate() {
                if index > 0 {
                    out.push(b' ');
                }
                number(out, *length);
            }
            out.extend_from_slice(b"] ");
            numbers(out, &[dash.phase]);
            b"d"
        }
        Op::SetFillCmyk(cmyk) => {
            numbers(out, cmyk);
            b"k"
        }
        Op::SetFillColor(components) => {
            numbers(out, components);
            b"sc"
        }
        Op::SetFillColorN(color) => {
            pattern_color(out, color);
            b"scn"
        }
        Op::SetFillColorSpace(space) => {
            name(out, space);
            b"cs"
        }
        Op::SetFillGray(gray) => {
            numbers(out, &[*gray]);
            b"g"
        }
        Op::SetFillRgb(rgb) => {
            numbers(out, rgb);
            b"rg"
        }
        Op::SetFlatness(value) => {
            numbers(out, &[*value]);
            b"i"
        }
        Op::SetFont(font) => {
            name(out, &font.name);
            numbers(out, &[font.size]);
            b"Tf"
        }
        Op::SetGlyphWidth(width) => {
            points(out, &[*width]);
            b"d0"
        }
        Op::SetGlyphWidthAndBox(metrics) => {
            points(out, &[metrics.width]);
            numbers(out, &metrics.bbox);
            b"d1"
        }
        Op::SetGraphicsState(state) => {
            name(out, state);
            b"gs"
        }
        Op::SetHorizontalScaling(value) => {
            numbers(out, &[*value]);
            b"Tz"
        }
        Op::SetLeading(value) => {
            numbers(out, &[*value]);
            b"TL"
        }
        Op::SetLineCap(style) => {
            integer(out, *style);
            b"J"
        }
        Op::SetLineJoin(style) => {
            integer(out, *style);
            b"j"
        }
        Op::SetLineWidth(width) => {
            numbers(out, &[*width]);
            b"w"
        }
        Op::SetMiterLimit(limit) => {
            numbers(out, &[*limit]);
            b"M"
        }
        Op::SetStrokeCmyk(cmyk) => {
            numbers(out, cmyk);
            b"K"
        }
        Op::SetStrokeColor(components) => {
            numbers(out, components);
            b"SC"
        }
        Op::SetStrokeColorN(color) => {
            pattern_color(out, color);
            b"SCN"
        }
        Op::SetStrokeColorSpace(space) => {
            name(out, space);
            b"CS"
        }
        Op::SetStrokeGray(gray) => {
            numbers(out, &[*gray]);
            b"G"
        }
        Op::SetStrokeRgb(rgb) => {
            numbers(out, rgb);
            b"RG"
        }
        Op::SetTextMatrix(matrix) => {
            transform(out, matrix);
            b"Tm"
        }
        Op::SetTextRenderingMode(mode) => {
            integer(out, *mode);
            b"Tr"
        }
        Op::SetTextRise(rise) => {
            numbers(out, &[*rise]);
            b"Ts"
        }
        Op::SetWordSpacing(value) => {
            numbers(out, &[*value]);
            b"Tw"
        }
        Op::ShowText(text) => {
            string(out, text);
            b"Tj"
        }
        Op::ShowTextAdjusted(pieces) => {
            out.push(b'[');
            for piece in pieces {
                match piece {
                    TextPiece::Adjustment(adjustment) => {
                        number(out, *adjustment);
                        out.push(b' ');
                    }
                    TextPiece::Text(text) => object(out, &Object::String(text.clone())),
                }
            }
            out.extend_from_slice(b"] ");
            b"TJ"
        }
        Op::Stroke => b"S",
        Op::Unknown(unknown) => {
            for operand in &unknown.operands {
                object(out, operand);
                out.push(b' ');
            }
            &unknown.name
        }
    }
}

// ========================================================================
// Operands
// ========================================================================

/// Writes an object; writing into a `Vec` cannot fail.
fn object(out: &mut Vec<u8>, value: &Object) {
    let _ = write_object(out, value);
}

fn name(out: &mut Vec<u8>, value: &Name) {
    object(out, &Object::Name(value.clone()));
    out.push(b' ');
}

fn string(out: &mut Vec<u8>, value: &PdfString) {
    object(out, &Object::String(value.clone()));
    out.push(b' ');
}

fn integer(out: &mut Vec<u8>, value: i32) {
    object(out, &Object::Integer(i64::from(value)));
    out.push(b' ');
}

/// Writes a number as briefly as it reads back exactly; a value that is
/// not finite, which no operator can take, is written as 0.
fn number(out: &mut Vec<u8>, value: f32) {
    use std::io::Write as _;
    let value = if value.is_finite() { value } else { 0.0 };
    let _ = write!(out, "{value}");
}

fn numbers(out: &mut Vec<u8>, values: &[f32]) {
    for &value in values {
        number(out, value);
        out.push(b' ');
    }
}

fn points(out: &mut Vec<u8>, values: &[Point]) {
    for point in values {
        numbers(out, &[point.x, point.y]);
    }
}

fn transform(out: &mut Vec<u8>, matrix: &Transform) {
    numbers(out, &[matrix.a, matrix.b, matrix.c, matrix.d, matrix.e, matrix.f]);
}

fn pattern_color(out: &mut Vec<u8>, color: &PatternColor) {
    numbers(out, &color.components);
    if let Some(pattern) = &color.pattern {
        name(out, pattern);
    }
}
