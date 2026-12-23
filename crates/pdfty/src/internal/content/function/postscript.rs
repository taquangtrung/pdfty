//! Type 4 functions: programs in the PostScript calculator subset, ISO
//! 32000-2, 7.10.5.
//!
//! A program is parsed once into nested blocks of operators and run on a
//! small operand stack. The subset has no loops, so a run takes at most as
//! many steps as the program has operators; the stack is capped as well.

// ========================================================================
// Constants
// ========================================================================

/// The deepest operand stack a program may build.
const MAX_STACK: usize = 100;

/// How deep `{ }` blocks may nest.
const MAX_BLOCK_DEPTH: usize = 128;

/// Degrees in a radian, as angles are divided and multiplied by it: its
/// rounding puts `360 sin` just below 0, so `atan` of it is near 360.
#[expect(clippy::excessive_precision, reason = "the digits that set how `360 sin` rounds")]
const DEGREES_PER_RADIAN: f32 = 57.295_779_513_1;

// ========================================================================
// Data Structures
// ========================================================================

/// A parsed calculator program.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Program {
    body: Vec<Instruction>,
}

/// One step of a program.
#[derive(Clone, Debug, PartialEq)]
enum Instruction {
    /// `{ then } if`.
    If(Vec<Instruction>),
    /// `{ then } { otherwise } ifelse`.
    IfElse(Branches),
    /// A number to push.
    Number(f32),
    Operator(Operator),
}

/// The two blocks of an `ifelse`.
#[derive(Clone, Debug, PartialEq)]
struct Branches {
    otherwise: Vec<Instruction>,
    then: Vec<Instruction>,
}

/// The operators of the calculator subset, besides `if` and `ifelse`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operator {
    Abs,
    Add,
    And,
    Atan,
    Bitshift,
    Ceiling,
    Copy,
    Cos,
    Cvi,
    Cvr,
    Div,
    Dup,
    Eq,
    Exch,
    Exp,
    False,
    Floor,
    Ge,
    Gt,
    Idiv,
    Index,
    Le,
    Ln,
    Log,
    Lt,
    Mod,
    Mul,
    Ne,
    Neg,
    Not,
    Or,
    Pop,
    Roll,
    Round,
    Sin,
    Sqrt,
    Sub,
    True,
    Truncate,
    Xor,
}

/// A value on the stack: the subset has numbers and booleans.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Value {
    Boolean(bool),
    Number(f32),
}

/// A token of the program text.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Token<'a> {
    Close,
    Number(f32),
    Open,
    Word(&'a [u8]),
}

// ========================================================================
// Program
// ========================================================================

impl Program {
    /// Parses a program `{ ... }`, or `None` if it is not one.
    pub(crate) fn parse(text: &[u8]) -> Option<Self> {
        let mut tokens = Tokens { text };
        if tokens.next()? != Token::Open {
            return None;
        }
        let body = parse_block(&mut tokens, 0)?;
        Some(Self { body })
    }

    /// Runs the program on `inputs`; its outputs are what the stack holds
    /// at the end, bottom first. A program that fails returns `None`.
    pub(crate) fn run(&self, inputs: &[f32]) -> Option<Vec<f32>> {
        let mut stack: Vec<Value> = inputs.iter().map(|&input| Value::Number(input)).collect();
        run_block(&self.body, &mut stack)?;
        stack
            .into_iter()
            .map(|value| match value {
                Value::Number(number) => Some(number),
                Value::Boolean(_) => None,
            })
            .collect()
    }
}

fn parse_block(tokens: &mut Tokens<'_>, depth: usize) -> Option<Vec<Instruction>> {
    if depth > MAX_BLOCK_DEPTH {
        return None;
    }
    let mut body = Vec::new();
    let mut pending: Vec<Vec<Instruction>> = Vec::new();
    loop {
        match tokens.next()? {
            Token::Close => return pending.is_empty().then_some(body),
            Token::Open => pending.push(parse_block(tokens, depth + 1)?),
            Token::Number(number) => body.push(Instruction::Number(number)),
            Token::Word(b"if") => {
                let then = pending.pop()?;
                pending.is_empty().then_some(())?;
                body.push(Instruction::If(then));
            }
            Token::Word(b"ifelse") => {
                let otherwise = pending.pop()?;
                let then = pending.pop()?;
                pending.is_empty().then_some(())?;
                body.push(Instruction::IfElse(Branches { otherwise, then }));
            }
            Token::Word(word) => body.push(Instruction::Operator(Operator::from_name(word)?)),
        }
    }
}

fn run_block(body: &[Instruction], stack: &mut Vec<Value>) -> Option<()> {
    for instruction in body {
        match instruction {
            Instruction::If(then) => {
                if pop_boolean(stack)? {
                    run_block(then, stack)?;
                }
            }
            Instruction::IfElse(branches) => {
                let branch = if pop_boolean(stack)? { &branches.then } else { &branches.otherwise };
                run_block(branch, stack)?;
            }
            Instruction::Number(number) => stack.push(Value::Number(*number)),
            Instruction::Operator(operator) => operator.apply(stack)?,
        }
        if stack.len() > MAX_STACK {
            return None;
        }
    }
    Some(())
}

fn pop(stack: &mut Vec<Value>) -> Option<Value> {
    stack.pop()
}

fn pop_number(stack: &mut Vec<Value>) -> Option<f32> {
    match stack.pop()? {
        Value::Number(number) => Some(number),
        Value::Boolean(_) => None,
    }
}

fn pop_boolean(stack: &mut Vec<Value>) -> Option<bool> {
    match stack.pop()? {
        Value::Boolean(boolean) => Some(boolean),
        Value::Number(_) => None,
    }
}

/// A count or index operand, which must be a whole number from 0.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "checked to be a small whole number"
)]
fn pop_count(stack: &mut Vec<Value>) -> Option<usize> {
    let number = pop_number(stack)?;
    (number >= 0.0 && number.fract() == 0.0 && number <= MAX_STACK as f32).then_some(number as usize)
}

/// A number as an integer, as `cvi` and the bitwise operators read it.
#[expect(clippy::cast_possible_truncation, reason = "PostScript integers are 32 bits")]
fn integer(number: f32) -> i32 {
    number.trunc() as i32
}

// ========================================================================
// Operator
// ========================================================================

impl Operator {
    fn from_name(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"abs" => Self::Abs,
            b"add" => Self::Add,
            b"and" => Self::And,
            b"atan" => Self::Atan,
            b"bitshift" => Self::Bitshift,
            b"ceiling" => Self::Ceiling,
            b"copy" => Self::Copy,
            b"cos" => Self::Cos,
            b"cvi" => Self::Cvi,
            b"cvr" => Self::Cvr,
            b"div" => Self::Div,
            b"dup" => Self::Dup,
            b"eq" => Self::Eq,
            b"exch" => Self::Exch,
            b"exp" => Self::Exp,
            b"false" => Self::False,
            b"floor" => Self::Floor,
            b"ge" => Self::Ge,
            b"gt" => Self::Gt,
            b"idiv" => Self::Idiv,
            b"index" => Self::Index,
            b"le" => Self::Le,
            b"ln" => Self::Ln,
            b"log" => Self::Log,
            b"lt" => Self::Lt,
            b"mod" => Self::Mod,
            b"mul" => Self::Mul,
            b"ne" => Self::Ne,
            b"neg" => Self::Neg,
            b"not" => Self::Not,
            b"or" => Self::Or,
            b"pop" => Self::Pop,
            b"roll" => Self::Roll,
            b"round" => Self::Round,
            b"sin" => Self::Sin,
            b"sqrt" => Self::Sqrt,
            b"sub" => Self::Sub,
            b"true" => Self::True,
            b"truncate" => Self::Truncate,
            b"xor" => Self::Xor,
            _ => return None,
        })
    }

    fn apply(self, stack: &mut Vec<Value>) -> Option<()> {
        match self {
            Self::Copy | Self::Dup | Self::Exch | Self::Index | Self::Pop | Self::Roll => self.apply_stack(stack),
            Self::And
            | Self::Eq
            | Self::False
            | Self::Ge
            | Self::Gt
            | Self::Le
            | Self::Lt
            | Self::Ne
            | Self::Not
            | Self::Or
            | Self::True
            | Self::Xor => self.apply_logic(stack),
            Self::Abs
            | Self::Add
            | Self::Atan
            | Self::Bitshift
            | Self::Ceiling
            | Self::Cos
            | Self::Cvi
            | Self::Cvr
            | Self::Div
            | Self::Exp
            | Self::Floor
            | Self::Idiv
            | Self::Ln
            | Self::Log
            | Self::Mod
            | Self::Mul
            | Self::Neg
            | Self::Round
            | Self::Sin
            | Self::Sqrt
            | Self::Sub
            | Self::Truncate => self.apply_arithmetic(stack),
        }
    }

    /// The operators that rearrange the stack.
    fn apply_stack(self, stack: &mut Vec<Value>) -> Option<()> {
        match self {
            Self::Copy => {
                let count = pop_count(stack)?;
                let start = stack.len().checked_sub(count)?;
                stack.extend_from_within(start..);
                Some(())
            }
            Self::Dup => {
                let top = *stack.last()?;
                stack.push(top);
                Some(())
            }
            Self::Exch => {
                let length = stack.len();
                (length >= 2).then(|| stack.swap(length - 1, length - 2))
            }
            Self::Index => {
                let index = pop_count(stack)?;
                let value = *stack.get(stack.len().checked_sub(index + 1)?)?;
                stack.push(value);
                Some(())
            }
            Self::Pop => pop(stack).map(|_| ()),
            Self::Roll => {
                let shift = pop_number(stack)?;
                let count = pop_count(stack)?;
                let start = stack.len().checked_sub(count)?;
                if count > 0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_possible_wrap,
                        reason = "count is at most MAX_STACK"
                    )]
                    let shift = integer(shift).rem_euclid(count as i32);
                    stack[start..].rotate_right(usize::try_from(shift).ok()?);
                }
                Some(())
            }
            Self::Abs
            | Self::Add
            | Self::And
            | Self::Atan
            | Self::Bitshift
            | Self::Ceiling
            | Self::Cos
            | Self::Cvi
            | Self::Cvr
            | Self::Div
            | Self::Eq
            | Self::Exp
            | Self::False
            | Self::Floor
            | Self::Ge
            | Self::Gt
            | Self::Idiv
            | Self::Le
            | Self::Ln
            | Self::Log
            | Self::Lt
            | Self::Mod
            | Self::Mul
            | Self::Ne
            | Self::Neg
            | Self::Not
            | Self::Or
            | Self::Round
            | Self::Sin
            | Self::Sqrt
            | Self::Sub
            | Self::True
            | Self::Truncate
            | Self::Xor => None,
        }
    }

    /// Comparisons and boolean or bitwise logic.
    fn apply_logic(self, stack: &mut Vec<Value>) -> Option<()> {
        let compare = |stack: &mut Vec<Value>, op: fn(f32, f32) -> bool| -> Option<()> {
            let right = pop_number(stack)?;
            let left = pop_number(stack)?;
            stack.push(Value::Boolean(op(left, right)));
            Some(())
        };
        // `and`, `or` and `xor` work on booleans, or bitwise on integers.
        let logic = |stack: &mut Vec<Value>, on_bool: fn(bool, bool) -> bool, on_int: fn(i32, i32) -> i32| {
            let value = match (pop(stack)?, pop(stack)?) {
                (Value::Boolean(right), Value::Boolean(left)) => Value::Boolean(on_bool(left, right)),
                #[expect(clippy::cast_precision_loss, reason = "PostScript integers as reals")]
                (Value::Number(right), Value::Number(left)) => {
                    Value::Number(on_int(integer(left), integer(right)) as f32)
                }
                (Value::Boolean(_), Value::Number(_)) | (Value::Number(_), Value::Boolean(_)) => return None,
            };
            stack.push(value);
            Some(())
        };
        match self {
            Self::And => logic(stack, |a, b| a && b, |a, b| a & b),
            Self::Eq => {
                let (right, left) = (pop(stack)?, pop(stack)?);
                stack.push(Value::Boolean(left == right));
                Some(())
            }
            Self::False => {
                stack.push(Value::Boolean(false));
                Some(())
            }
            Self::Ge => compare(stack, |a, b| a >= b),
            Self::Gt => compare(stack, |a, b| a > b),
            Self::Le => compare(stack, |a, b| a <= b),
            Self::Lt => compare(stack, |a, b| a < b),
            Self::Ne => {
                let (right, left) = (pop(stack)?, pop(stack)?);
                stack.push(Value::Boolean(left != right));
                Some(())
            }
            Self::Not => {
                let value = match pop(stack)? {
                    Value::Boolean(boolean) => Value::Boolean(!boolean),
                    #[expect(clippy::cast_precision_loss, reason = "PostScript integers as reals")]
                    Value::Number(number) => Value::Number(!integer(number) as f32),
                };
                stack.push(value);
                Some(())
            }
            Self::Or => logic(stack, |a, b| a || b, |a, b| a | b),
            Self::True => {
                stack.push(Value::Boolean(true));
                Some(())
            }
            Self::Xor => logic(stack, |a, b| a != b, |a, b| a ^ b),
            Self::Abs
            | Self::Add
            | Self::Atan
            | Self::Bitshift
            | Self::Ceiling
            | Self::Copy
            | Self::Cos
            | Self::Cvi
            | Self::Cvr
            | Self::Div
            | Self::Dup
            | Self::Exch
            | Self::Exp
            | Self::Floor
            | Self::Idiv
            | Self::Index
            | Self::Ln
            | Self::Log
            | Self::Mod
            | Self::Mul
            | Self::Neg
            | Self::Pop
            | Self::Roll
            | Self::Round
            | Self::Sin
            | Self::Sqrt
            | Self::Sub
            | Self::Truncate => None,
        }
    }

    /// The numeric operators.
    fn apply_arithmetic(self, stack: &mut Vec<Value>) -> Option<()> {
        let unary = |stack: &mut Vec<Value>, op: fn(f32) -> f32| -> Option<()> {
            let value = pop_number(stack)?;
            stack.push(Value::Number(op(value)));
            Some(())
        };
        let binary = |stack: &mut Vec<Value>, op: fn(f32, f32) -> Option<f32>| -> Option<()> {
            let right = pop_number(stack)?;
            let left = pop_number(stack)?;
            stack.push(Value::Number(op(left, right)?));
            Some(())
        };
        match self {
            Self::Abs => unary(stack, f32::abs),
            Self::Add => binary(stack, |a, b| Some(a + b)),
            Self::Atan => binary(stack, |y, x| {
                let degrees = y.atan2(x) * DEGREES_PER_RADIAN;
                Some(if degrees < 0.0 { degrees + 360.0 } else { degrees })
            }),
            #[expect(clippy::cast_precision_loss, reason = "PostScript integers as reals")]
            Self::Bitshift => binary(stack, |value, shift| {
                let (value, shift) = (integer(value), integer(shift));
                let shifted = if shift >= 0 {
                    value.checked_shl(shift.unsigned_abs())
                } else {
                    value.checked_shr(shift.unsigned_abs())
                };
                Some(shifted.unwrap_or(0) as f32)
            }),
            Self::Ceiling => unary(stack, f32::ceil),
            Self::Cos => unary(stack, |degrees| (degrees / DEGREES_PER_RADIAN).cos()),
            Self::Cvi | Self::Truncate => unary(stack, f32::trunc),
            Self::Cvr => unary(stack, |value| value),
            Self::Div => binary(stack, |a, b| (b != 0.0).then(|| a / b)),
            Self::Exp => binary(stack, |base, exponent| Some(base.powf(exponent))),
            Self::Floor => unary(stack, f32::floor),
            #[expect(clippy::cast_precision_loss, reason = "PostScript integers as reals")]
            Self::Idiv => binary(stack, |a, b| integer(a).checked_div(integer(b)).map(|quotient| quotient as f32)),
            Self::Ln => unary(stack, f32::ln),
            Self::Log => unary(stack, f32::log10),
            #[expect(clippy::cast_precision_loss, reason = "PostScript integers as reals")]
            Self::Mod => binary(stack, |a, b| integer(a).checked_rem(integer(b)).map(|remainder| remainder as f32)),
            Self::Mul => binary(stack, |a, b| Some(a * b)),
            Self::Neg => unary(stack, |value| -value),
            Self::Round => unary(stack, |value| (value + 0.5).floor()),
            Self::Sin => unary(stack, |degrees| (degrees / DEGREES_PER_RADIAN).sin()),
            Self::Sqrt => unary(stack, f32::sqrt),
            Self::Sub => binary(stack, |a, b| Some(a - b)),
            Self::And
            | Self::Copy
            | Self::Dup
            | Self::Eq
            | Self::Exch
            | Self::False
            | Self::Ge
            | Self::Gt
            | Self::Index
            | Self::Le
            | Self::Lt
            | Self::Ne
            | Self::Not
            | Self::Or
            | Self::Pop
            | Self::Roll
            | Self::True
            | Self::Xor => None,
        }
    }
}

// ========================================================================
// Tokens
// ========================================================================

/// Splits program text into braces, numbers and words.
struct Tokens<'a> {
    text: &'a [u8],
}

impl<'a> Tokens<'a> {
    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let (&first, rest) = self.text.split_first()?;
            match first {
                b'%' => {
                    let end =
                        self.text.iter().position(|&byte| byte == b'\n' || byte == b'\r').unwrap_or(self.text.len());
                    self.text = &self.text[end..];
                }
                b'{' => {
                    self.text = rest;
                    return Some(Token::Open);
                }
                b'}' => {
                    self.text = rest;
                    return Some(Token::Close);
                }
                byte if byte.is_ascii_whitespace() || byte == 0 => self.text = rest,
                _ => {
                    let end = self
                        .text
                        .iter()
                        .position(|&byte| byte.is_ascii_whitespace() || byte == 0 || matches!(byte, b'{' | b'}' | b'%'))
                        .unwrap_or(self.text.len());
                    let (word, rest) = self.text.split_at(end);
                    self.text = rest;
                    let number = std::str::from_utf8(word).ok().and_then(|word| word.parse::<f32>().ok());
                    return Some(number.map_or(Token::Word(word), Token::Number));
                }
            }
        }
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn run(program: &str, inputs: &[f32]) -> Option<Vec<f32>> {
        Program::parse(program.as_bytes())?.run(inputs)
    }

    #[test]
    fn test_tint_transform_to_cmyk() {
        // A spot color as a CMYK tint, as Illustrator writes them.
        let program = "{ dup 0.2 mul exch dup 0 mul exch dup 0.9 mul exch 0 mul }";
        assert_eq!(run(program, &[0.5]), Some(vec![0.1, 0.0, 0.45, 0.0]));
    }

    #[test]
    fn test_angle_at_a_full_turn_rounds_just_under_it() {
        // The sine of 360 degrees comes out just below 0, so the angle of
        // it over 1 is just under 360, not just over 0.
        let angle = run("{ 360 sin 1 atan }", &[]).unwrap()[0];
        assert!(angle > 359.0, "{angle}");
    }

    #[test]
    fn test_ifelse_takes_the_right_branch() {
        let program = "{ dup 0.5 gt { pop 1 } { 2 mul } ifelse }";
        assert_eq!(run(program, &[0.75]), Some(vec![1.0]));
        assert_eq!(run(program, &[0.25]), Some(vec![0.5]));
    }

    #[test]
    fn test_roll_and_index_move_the_stack() {
        assert_eq!(run("{ 3 1 roll }", &[1.0, 2.0, 3.0]), Some(vec![3.0, 1.0, 2.0]));
        assert_eq!(run("{ 3 -1 roll }", &[1.0, 2.0, 3.0]), Some(vec![2.0, 3.0, 1.0]));
        assert_eq!(run("{ 2 index }", &[1.0, 2.0, 3.0]), Some(vec![1.0, 2.0, 3.0, 1.0]));
    }

    #[test]
    fn test_deep_ifelse_chains_run_but_runaway_nesting_fails() {
        // A gradient's stops as 40 nested ifelse blocks, as some producers
        // write them.
        let nested = |depth: usize| {
            let mut program = String::from("{ pop 7 }");
            for _ in 1..depth {
                program = format!("{{ dup 0 lt {{ pop 1 }} {program} ifelse }}");
            }
            program
        };
        assert_eq!(run(&nested(40), &[0.5]), Some(vec![7.0]));
        assert!(Program::parse(nested(MAX_BLOCK_DEPTH + 2).as_bytes()).is_none());
    }

    #[test]
    fn test_bad_programs_fail_instead_of_panicking() {
        assert_eq!(run("{ pop pop }", &[1.0]), None);
        assert_eq!(run("{ 1 0 idiv }", &[]), None);
        assert_eq!(run("{ 1 { 2 } }", &[]), None);
        assert!(Program::parse(b"{ 1 frobnicate }").is_none());
        assert!(Program::parse(b"{ 1 2").is_none());
    }
}
