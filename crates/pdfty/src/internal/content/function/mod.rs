//! PDF functions, as shadings and tint transforms use them: sampled (type
//! 0), exponential (type 2), stitching (type 3) and PostScript calculator
//! (type 4) functions.

mod postscript;

use std::sync::Arc;

use crate::internal::core::error::Result;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object};

use crate::internal::content::function::postscript::Program;
use crate::internal::content::stream::decode_stream;

// ========================================================================
// Constants
// ========================================================================

/// How deep stitching functions may nest.
const MAX_DEPTH: usize = 8;

/// The most inputs a sampled function may take; each doubles the samples
/// one evaluation reads.
const MAX_SAMPLED_INPUTS: usize = 8;

const SAMPLED: i64 = 0;
const EXPONENTIAL: i64 = 2;
const STITCHING: i64 = 3;
const POSTSCRIPT: i64 = 4;

// ========================================================================
// Data Structures
// ========================================================================

/// A function from numbers to numbers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Function {
    Exponential(Exponential),
    /// An array of functions, one output each, as `/Function` may give.
    Joined(Vec<Function>),
    PostScript(PostScript),
    Sampled(Sampled),
    Stitching(Stitching),
}

/// Type 2: `c0 + x^n * (c1 - c0)`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Exponential {
    c0: Vec<f32>,
    c1: Vec<f32>,
    domain: [f32; 2],
    exponent: f32,
    /// `/Range`, if given: see [`limit_to_range`].
    range: Option<Vec<f32>>,
}

/// Type 4: a calculator program, its inputs and outputs clipped.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PostScript {
    domain: Vec<f32>,
    program: Program,
    range: Vec<f32>,
}

/// Type 0: a table of outputs over a grid of inputs, interpolated
/// linearly in each input.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sampled {
    decode: Vec<f32>,
    /// Each input's domain.
    domain: Vec<[f32; 2]>,
    /// Where each input's domain lands in its samples.
    encode: Vec<[f32; 2]>,
    outputs: usize,
    range: Vec<f32>,
    /// Each sample's outputs, scaled to 0..=1, the first input fastest.
    samples: Vec<f32>,
    /// How many samples each input has.
    sizes: Vec<usize>,
}

/// Type 3: one function per subdomain between `bounds`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Stitching {
    bounds: Vec<f32>,
    domain: [f32; 2],
    encode: Vec<f32>,
    functions: Vec<Arc<Function>>,
    /// `/Range`, if given: see [`limit_to_range`].
    range: Option<Vec<f32>>,
}

// ========================================================================
// Function
// ========================================================================

impl Function {
    /// The function `object` describes, or `None` if it is not one this
    /// module reads. A function in an object of its own is read once and
    /// shared, as a page may name it from thousands of color spaces.
    pub(crate) fn read(store: &Store, object: &Object) -> Result<Option<Arc<Self>>> {
        Self::read_shared(store, object, 0)
    }

    /// Reads `object` at stitching depth `depth`; one in an object of its
    /// own is read once and shared, so a stitching function that names the
    /// same function many times, at every level, is not read once per path.
    fn read_shared(store: &Store, object: &Object, depth: usize) -> Result<Option<Arc<Self>>> {
        let Some(id) = object.as_reference() else {
            return Ok(Self::read_nested(store, object, depth)?.map(Arc::new));
        };
        let read = store.derived(id, || Ok(Self::read_nested(store, object, depth)?.map(Arc::new)))?;
        Ok(Option::clone(&read))
    }

    fn read_nested(store: &Store, object: &Object, depth: usize) -> Result<Option<Self>> {
        if depth > MAX_DEPTH {
            return Ok(None);
        }
        let object = store.resolve(object)?;
        let (dict, stream) = match &*object {
            Object::Dictionary(dict) => (dict, None),
            Object::Stream(stream) => (&stream.dict, Some(stream)),
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Integer(_)
            | Object::Name(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::String(_) => return Ok(None),
        };
        let numbers = |key: &[u8]| -> Result<Option<Vec<f32>>> {
            Ok(store.get_key(dict, key)?.and_then(|value| numbers(&value)))
        };
        let domains = numbers(b"Domain")?.unwrap_or_else(|| vec![0.0, 1.0]);
        let domain = pair(&domains).unwrap_or([0.0, 1.0]);
        let kind = store.get_key(dict, b"FunctionType")?.and_then(|kind| kind.as_integer().ok());
        Ok(match kind {
            Some(EXPONENTIAL) => {
                let c0 = numbers(b"C0")?.unwrap_or_else(|| vec![0.0]);
                let c1 = numbers(b"C1")?.unwrap_or_else(|| vec![1.0]);
                #[expect(clippy::cast_possible_truncation, reason = "function values are f32")]
                let exponent = store.get_key(dict, b"N")?.and_then(|n| n.as_number().ok()).unwrap_or(1.0) as f32;
                let range = numbers(b"Range")?;
                Some(Self::Exponential(Exponential { c0, c1, domain, exponent, range }))
            }
            Some(STITCHING) => {
                let Some(list) = store.get_key(dict, b"Functions")? else { return Ok(None) };
                let mut functions = Vec::new();
                for function in list.as_array().unwrap_or_default() {
                    let Some(function) = Self::read_shared(store, function, depth + 1)? else { return Ok(None) };
                    functions.push(function);
                }
                let bounds = numbers(b"Bounds")?.unwrap_or_default();
                let encode = numbers(b"Encode")?.unwrap_or_default();
                let fits =
                    !functions.is_empty() && bounds.len() + 1 == functions.len() && encode.len() >= 2 * functions.len();
                let range = numbers(b"Range")?;
                fits.then_some(Self::Stitching(Stitching { bounds, domain, encode, functions, range }))
            }
            Some(SAMPLED) => match stream {
                Some(stream) => {
                    Sampled::read(store, dict, &decode_stream(store, stream)?, &domains)?.map(Self::Sampled)
                }
                None => None,
            },
            Some(POSTSCRIPT) => match stream {
                Some(stream) => Program::parse(&decode_stream(store, stream)?).map(|program| {
                    let range = numbers(b"Range").ok().flatten().unwrap_or_default();
                    Self::PostScript(PostScript { domain: domains, program, range })
                }),
                None => None,
            },
            Some(_) | None => None,
        })
    }

    /// The outputs at `inputs`, each clipped to its domain. A function of
    /// one input reads the first; a PostScript program that fails gives
    /// no outputs.
    pub(crate) fn evaluate(&self, inputs: &[f32]) -> Vec<f32> {
        let x = inputs.first().copied().unwrap_or(0.0);
        match self {
            Self::Exponential(function) => {
                let x = clip(x, function.domain);
                let scale = x.powf(function.exponent);
                let outputs = function.c0.iter().zip(&function.c1).map(|(&c0, &c1)| c0 + scale * (c1 - c0)).collect();
                limit_to_range(outputs, function.range.as_deref())
            }
            Self::Joined(functions) => functions.iter().flat_map(|function| function.evaluate(inputs)).collect(),
            Self::PostScript(function) => function.evaluate(inputs),
            Self::Sampled(function) => function.evaluate(inputs),
            Self::Stitching(function) => {
                let x = clip(x, function.domain);
                let index = function.bounds.partition_point(|&bound| bound <= x).min(function.functions.len() - 1);
                let low = if index == 0 { function.domain[0] } else { function.bounds[index - 1] };
                let high = function.bounds.get(index).copied().unwrap_or(function.domain[1]);
                let (e0, e1) = (function.encode[2 * index], function.encode[2 * index + 1]);
                let outputs = function.functions[index].evaluate(&[interpolate(x, [low, high], [e0, e1])]);
                limit_to_range(outputs, function.range.as_deref())
            }
        }
    }
}

impl PostScript {
    fn evaluate(&self, inputs: &[f32]) -> Vec<f32> {
        let clipped: Vec<f32> = inputs
            .iter()
            .enumerate()
            .map(|(index, &input)| {
                pair(self.domain.get(2 * index..).unwrap_or_default()).map_or(input, |domain| clip(input, domain))
            })
            .collect();
        let stack = self.program.run(&clipped).unwrap_or_default();
        // The outputs are the top of the stack, the last output topmost; a
        // short stack leaves the first outputs at 0.
        let mut outputs = vec![0.0; self.range.len() / 2];
        if outputs.is_empty() {
            outputs = stack;
        } else {
            for (output, value) in outputs.iter_mut().rev().zip(stack.iter().rev()) {
                *output = *value;
            }
        }
        for (index, output) in outputs.iter_mut().enumerate() {
            if let Some(range) = pair(self.range.get(2 * index..).unwrap_or_default()) {
                *output = clip(*output, range);
            }
        }
        outputs
    }
}

impl Sampled {
    fn read(store: &Store, dict: &Dictionary, data: &[u8], domains: &[f32]) -> Result<Option<Self>> {
        let numbers = |key: &[u8]| -> Result<Option<Vec<f32>>> {
            Ok(store.get_key(dict, key)?.and_then(|value| numbers(&value)))
        };
        let Some(range) = numbers(b"Range")? else { return Ok(None) };
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "sample counts, checked below")]
        let sizes: Vec<usize> =
            numbers(b"Size")?.unwrap_or_default().iter().map(|&size| size.max(0.0) as usize).collect();
        let bits = store.get_key(dict, b"BitsPerSample")?.and_then(|bits| bits.as_integer().ok()).unwrap_or(8);
        let outputs = range.len() / 2;
        let Ok(bits) = u32::try_from(bits) else { return Ok(None) };
        let cap = usize::try_from(store.limits().max_function_samples).unwrap_or(usize::MAX);
        let count = sizes.iter().try_fold(1usize, |count, &size| count.checked_mul(size));
        let Some(count) = count.filter(|&count| count > 0 && count.saturating_mul(outputs) <= cap) else {
            return Ok(None);
        };
        let inputs = sizes.len();
        if inputs == 0
            || inputs > MAX_SAMPLED_INPUTS
            || outputs == 0
            || !matches!(bits, 1 | 2 | 4 | 8 | 12 | 16 | 24 | 32)
        {
            return Ok(None);
        }
        #[expect(clippy::cast_precision_loss, reason = "the largest sample is exact enough")]
        let max = ((1u64 << bits) - 1) as f32;
        #[expect(clippy::cast_precision_loss, reason = "a sample value")]
        let samples =
            (0..count * outputs).map(|index| read_bits(data, index * bits as usize, bits) as f32 / max).collect();
        let domain: Vec<[f32; 2]> =
            (0..inputs).map(|input| pair(&domains[(2 * input).min(domains.len())..]).unwrap_or([0.0, 1.0])).collect();
        let encode_values = numbers(b"Encode")?.unwrap_or_default();
        #[expect(clippy::cast_precision_loss, reason = "a sample count")]
        let encode: Vec<[f32; 2]> = (0..inputs)
            .map(|input| {
                pair(encode_values.get(2 * input..).unwrap_or_default()).unwrap_or([0.0, (sizes[input] - 1) as f32])
            })
            .collect();
        let decode = numbers(b"Decode")?.filter(|decode| decode.len() >= 2 * outputs).unwrap_or_else(|| range.clone());
        Ok(Some(Self { decode, domain, encode, outputs, range, samples, sizes }))
    }

    fn evaluate(&self, inputs: &[f32]) -> Vec<f32> {
        // Each input's sample below it and how far it lies toward the next.
        let cells: Vec<(usize, usize, f32)> = self
            .sizes
            .iter()
            .enumerate()
            .map(|(input, &size)| {
                let x = inputs.get(input).copied().unwrap_or(0.0);
                #[expect(clippy::cast_precision_loss, reason = "a sample count")]
                let last = (size - 1) as f32;
                let domain = self.domain[input];
                let position = interpolate(clip(x, domain), domain, self.encode[input]).clamp(0.0, last);
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to the samples")]
                let below = position.floor() as usize;
                #[expect(clippy::cast_precision_loss, reason = "a sample index")]
                let fraction = position - below as f32;
                (below, (below + 1).min(size - 1), fraction)
            })
            .collect();
        let mut values = vec![0.0; self.outputs];
        for corner in 0..1usize << cells.len() {
            let mut weight = 1.0;
            let mut index = 0;
            let mut stride = 1;
            for (input, &(below, above, fraction)) in cells.iter().enumerate() {
                let upper = corner >> input & 1 == 1;
                weight *= if upper { fraction } else { 1.0 - fraction };
                index += if upper { above } else { below } * stride;
                stride *= self.sizes[input];
            }
            if weight != 0.0 {
                for (output, value) in values.iter_mut().enumerate() {
                    *value += weight * self.samples[index * self.outputs + output];
                }
            }
        }
        values
            .iter()
            .enumerate()
            .map(|(output, &value)| {
                let decoded = self.decode[2 * output] + value * (self.decode[2 * output + 1] - self.decode[2 * output]);
                clip(decoded, [self.range[2 * output], self.range[2 * output + 1]])
            })
            .collect()
    }
}

/// `bits` bits from bit `start`, most significant first.
fn read_bits(data: &[u8], start: usize, bits: u32) -> u64 {
    (0..bits as usize).fold(0, |value, bit| {
        let at = start + bit;
        let set = data.get(at / 8).is_some_and(|byte| byte >> (7 - at % 8) & 1 == 1);
        value << 1 | u64::from(set)
    })
}

fn numbers(object: &Object) -> Option<Vec<f32>> {
    #[expect(clippy::cast_possible_truncation, reason = "function values are f32")]
    object.as_array().ok()?.iter().map(|item| item.as_number().ok().map(|value| value as f32)).collect()
}

fn pair(values: &[f32]) -> Option<[f32; 2]> {
    Some([*values.first()?, *values.get(1)?])
}

/// `outputs` cut to a `/Range`: as many outputs as it
/// has pairs, at least one, those missing 0, each clipped to its pair,
/// whose missing ends are 0 too. Without a range, `outputs` as they are.
fn limit_to_range(mut outputs: Vec<f32>, range: Option<&[f32]>) -> Vec<f32> {
    let Some(range) = range else { return outputs };
    outputs.resize((range.len() / 2).max(1), 0.0);
    for (index, output) in outputs.iter_mut().enumerate() {
        let end = |at: usize| range.get(at).copied().unwrap_or(0.0);
        *output = clip(*output, [end(2 * index), end(2 * index + 1)]);
    }
    outputs
}

fn clip(x: f32, [low, high]: [f32; 2]) -> f32 {
    if low <= high { x.clamp(low, high) } else { x.clamp(high, low) }
}

/// `x` mapped linearly from `from` to `to`.
fn interpolate(x: f32, from: [f32; 2], to: [f32; 2]) -> f32 {
    let span = from[1] - from[0];
    if span == 0.0 { to[0] } else { to[0] + (x - from[0]) * (to[1] - to[0]) / span }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use crate::internal::core::syntax::Name;

    use super::*;

    fn exponential(c0: f32, c1: f32) -> Function {
        Function::Exponential(Exponential {
            c0: vec![c0],
            c1: vec![c1],
            domain: [0.0, 1.0],
            exponent: 1.0,
            range: None,
        })
    }

    #[test]
    fn test_stitching_picks_subdomain_and_encodes() {
        // 0..0.5 rises 0 to 1; 0.5..1 runs its function backwards.
        let function = Function::Stitching(Stitching {
            bounds: vec![0.5],
            domain: [0.0, 1.0],
            encode: vec![0.0, 1.0, 1.0, 0.0],
            functions: vec![Arc::new(exponential(0.0, 1.0)), Arc::new(exponential(10.0, 20.0))],
            range: None,
        });
        assert_eq!(function.evaluate(&[0.25]), [0.5]);
        assert_eq!(function.evaluate(&[0.75]), [15.0]);
        assert_eq!(function.evaluate(&[1.0]), [10.0]);
    }

    #[test]
    fn test_function_named_twice_by_a_stitching_function_is_read_once() {
        // Read once per path, a function named twice at each of eight
        // levels is read 2^8 times; with sixteen names per level, 16^8.
        let mut store = Store::new(Limits::default());
        let mut leaf = Dictionary::new();
        leaf.insert(b"FunctionType", EXPONENTIAL);
        leaf.insert(b"Domain", Object::Array(vec![0.into(), 1.into()]));
        let mut next = Object::Reference(store.insert(Object::Dictionary(leaf)));
        for _ in 0..MAX_DEPTH {
            let mut stitched = Dictionary::new();
            stitched.insert(b"FunctionType", STITCHING);
            stitched.insert(b"Functions", Object::Array(vec![next.clone(), next]));
            stitched.insert(b"Bounds", Object::Array(vec![Object::Real(0.5)]));
            stitched.insert(b"Encode", Object::Array(vec![0.into(), 1.into(), 0.into(), 1.into()]));
            next = Object::Reference(store.insert(Object::Dictionary(stitched)));
        }
        let read = Function::read(&store, &next).unwrap().unwrap();
        let Function::Stitching(top) = &*read else { panic!("not a stitching function: {read:?}") };
        assert!(Arc::ptr_eq(&top.functions[0], &top.functions[1]));
    }

    #[test]
    fn test_range_sets_the_outputs_and_clips_them() {
        let three = Exponential {
            c0: vec![0.0, 0.0, 0.0],
            c1: vec![1.0, 1.0, 1.0],
            domain: [0.0, 1.0],
            exponent: 1.0,
            range: Some(vec![0.0, 0.5, 0.0, 1.0]),
        };
        // Two pairs: two outputs, the first clipped.
        assert_eq!(Function::Exponential(three.clone()).evaluate(&[0.8]), [0.5, 0.8]);
        // An empty range still gives one output, clipped to 0 to 0.
        let stitched = Function::Stitching(Stitching {
            bounds: Vec::new(),
            domain: [0.0, 1.0],
            encode: vec![0.0, 1.0],
            functions: vec![Arc::new(Function::Exponential(Exponential { range: None, ..three }))],
            range: Some(Vec::new()),
        });
        assert_eq!(stitched.evaluate(&[0.8]), [0.0]);
    }

    #[test]
    fn test_postscript_outputs_are_the_top_of_the_stack() {
        let program = |source: &[u8]| postscript::Program::parse(source).unwrap();
        let function = |source: &[u8]| PostScript {
            domain: vec![0.0, 1.0],
            program: program(source),
            range: vec![0.0, 9.0, 0.0, 9.0],
        };
        // One value too many: the bottom one is not an output.
        assert_eq!(function(b"{ 7 8 }").evaluate(&[1.0]), [7.0, 8.0]);
        // One too few: the first output is 0.
        assert_eq!(function(b"{ pop 5 }").evaluate(&[1.0]), [0.0, 5.0]);
    }

    #[test]
    fn test_sampled_past_the_sample_cap_is_not_read() {
        let dict = Dictionary::from_iter([
            (Name::from(b"Range"), Object::Array([0, 1, 0, 1].map(Object::Integer).to_vec())),
            (Name::from(b"Size"), Object::Array(vec![Object::Integer(3)])),
        ]);
        // Three samples of two outputs each.
        let read = |cap: u64| {
            let store = Store::new(Limits::default().with_max_function_samples(cap));
            Sampled::read(&store, &dict, &[0; 6], &[0.0, 1.0]).unwrap()
        };
        assert!(read(6).is_some());
        assert!(read(5).is_none());
    }

    #[test]
    fn test_sampled_interpolates_and_decodes() {
        let function = Sampled {
            decode: vec![0.0, 100.0],
            domain: vec![[0.0, 1.0]],
            encode: vec![[0.0, 2.0]],
            outputs: 1,
            range: vec![0.0, 100.0],
            samples: vec![0.0, 1.0, 0.5],
            sizes: vec![3],
        };
        assert_eq!(function.evaluate(&[0.25]), [50.0]);
        assert_eq!(function.evaluate(&[0.75]), [75.0]);
    }

    #[test]
    fn test_sampled_interpolates_in_two_inputs() {
        // A 2 by 2 grid, the first input fastest: 0 at (0, 0), 1 at (1, 0),
        // 0 at (0, 1), 0 at (1, 1).
        let function = Sampled {
            decode: vec![0.0, 1.0],
            domain: vec![[0.0, 1.0], [0.0, 1.0]],
            encode: vec![[0.0, 1.0], [0.0, 1.0]],
            outputs: 1,
            range: vec![0.0, 1.0],
            samples: vec![0.0, 1.0, 0.0, 0.0],
            sizes: vec![2, 2],
        };
        assert_eq!(function.evaluate(&[1.0, 0.0]), [1.0]);
        assert_eq!(function.evaluate(&[0.0, 1.0]), [0.0]);
        assert_eq!(function.evaluate(&[0.5, 0.5]), [0.25]);
    }
}
