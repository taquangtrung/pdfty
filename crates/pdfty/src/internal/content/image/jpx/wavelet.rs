//! The inverse wavelet transforms (ITU-T T.800, Annex F): each level joins
//! a resolution's low and high bands into the next resolution.

// ========================================================================
// Constants
// ========================================================================

// The steps of the irreversible transform, last one first, and its scale.
const DELTA: f32 = 0.443_506_85;
const GAMMA: f32 = 0.882_911_1;
const BETA: f32 = -0.052_980_12;
const ALPHA: f32 = -1.586_134_3;
const SCALE: f32 = 1.230_174_1;

/// The columns transformed together, so that they fit the processor's
/// nearest memory and its widest registers.
const COLUMNS: usize = 32;

// ========================================================================
// Data Structures
// ========================================================================

/// A coefficient, in whole numbers for the reversible transform and in
/// real ones for the irreversible.
pub(super) trait Coefficient: Copy + Default {
    /// Joins the low and high coefficients of lines `step` values long.
    /// `is_odd` says that a high line comes first.
    fn join(low: &mut [Self], high: &mut [Self], step: usize, is_odd: bool);

    /// The only line of a signal, if it is a high one.
    fn lone_high(self) -> Self;
}

/// One level: the resolution it makes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Level {
    /// Whether its first column and row have odd places.
    pub(super) is_odd: [bool; 2],
    pub(super) size: [usize; 2],
}

// ========================================================================
// Coefficients
// ========================================================================

impl Coefficient for i32 {
    #[inline(never)]
    fn join(low: &mut [Self], high: &mut [Self], step: usize, is_odd: bool) {
        // The data may be damaged, so no sum is sure to fit.
        lift(low, high, step, is_odd, |low, a, b| low.wrapping_sub(a.wrapping_add(b).wrapping_add(2) >> 2));
        lift(high, low, step, !is_odd, |high, a, b| high.wrapping_add(a.wrapping_add(b) >> 1));
    }

    fn lone_high(self) -> Self {
        self >> 1
    }
}

impl Coefficient for f32 {
    #[inline(never)]
    fn join(low: &mut [Self], high: &mut [Self], step: usize, is_odd: bool) {
        for value in &mut *low {
            *value *= SCALE;
        }
        for value in &mut *high {
            *value *= 1.0 / SCALE;
        }
        lift(low, high, step, is_odd, |low, a, b| low - DELTA * (a + b));
        lift(high, low, step, !is_odd, |high, a, b| high - GAMMA * (a + b));
        lift(low, high, step, is_odd, |low, a, b| low - BETA * (a + b));
        lift(high, low, step, !is_odd, |high, a, b| high - ALPHA * (a + b));
    }

    fn lone_high(self) -> Self {
        self * 0.5
    }
}

/// Changes each line of `targets` by the lines of `sources` before and
/// after it. The first line of `sources` comes after the first of `targets`
/// unless `is_after`, when it comes before. Where there is no line on one
/// side, the one on the other counts twice.
#[inline]
fn lift<T: Copy>(targets: &mut [T], sources: &[T], step: usize, is_after: bool, change: impl Fn(T, T, T) -> T) {
    let (first, targets) =
        if is_after { (&mut [][..], targets) } else { targets.split_at_mut(step.min(targets.len())) };
    for (target, &source) in first.iter_mut().zip(sources) {
        *target = change(*target, source, source);
    }
    let both = sources.len().saturating_sub(step).min(targets.len());
    let (between, last) = targets.split_at_mut(both);
    for ((target, &before), &after) in between.iter_mut().zip(sources).zip(&sources[step.min(sources.len())..]) {
        *target = change(*target, before, after);
    }
    for (target, &source) in last.iter_mut().zip(&sources[both..]) {
        *target = change(*target, source, source);
    }
}

// ========================================================================
// Transform
// ========================================================================

/// Undoes the transform's `levels`, the smallest first, on `plane`, whose
/// rows are `row_len` long. Each level's bands lie in the quarters of its
/// area, the low ones first.
pub(super) fn join_levels<T: Coefficient>(plane: &mut [T], row_len: usize, levels: &[Level]) {
    let mut line = Vec::new();
    let mut columns = Vec::new();
    for level in levels {
        let [width, height] = level.size;
        let rows = plane.chunks_mut(row_len.max(1)).take(height);
        join_rows(rows.map(|row| &mut row[..width]), level.is_odd[0], &mut line);
        for x in (0..width).step_by(COLUMNS) {
            let count = (width - x).min(COLUMNS);
            join_columns(plane, row_len, x, count, height, level.is_odd[1], &mut columns);
        }
    }
}

/// How many of `len` lines are low ones.
fn low_count(len: usize, is_odd: bool) -> usize {
    if is_odd { len / 2 } else { len.div_ceil(2) }
}

fn join_rows<'a, T: Coefficient + 'a>(rows: impl Iterator<Item = &'a mut [T]>, is_odd: bool, line: &mut Vec<T>) {
    for row in rows {
        if row.len() == 1 {
            if is_odd {
                row[0] = row[0].lone_high();
            }
            continue;
        }
        line.clear();
        line.extend_from_slice(row);
        let (low, high) = line.split_at_mut(low_count(row.len(), is_odd));
        T::join(low, high, 1, is_odd);
        let (first, second) = if is_odd { (&*high, &*low) } else { (&*low, &*high) };
        let (pairs, rest) = row.as_chunks_mut::<2>();
        for ((pair, &first), &second) in pairs.iter_mut().zip(first).zip(second) {
            pair[0] = first;
            pair[1] = second;
        }
        if let ([last], Some(&value)) = (rest, first.last()) {
            *last = value;
        }
    }
}

/// Joins the `count` columns from `x` on.
fn join_columns<T: Coefficient>(
    plane: &mut [T],
    row_len: usize,
    x: usize,
    count: usize,
    height: usize,
    is_odd: bool,
    columns: &mut Vec<T>,
) {
    if height == 1 {
        if is_odd {
            for value in &mut plane[x..x + count] {
                *value = value.lone_high();
            }
        }
        return;
    }
    columns.clear();
    for y in 0..height {
        columns.extend_from_slice(&plane[y * row_len + x..][..count]);
    }
    let low_rows = low_count(height, is_odd);
    let (low, high) = columns.split_at_mut(low_rows * count);
    T::join(low, high, count, is_odd);
    let (low, high) = (low.chunks_exact(count), high.chunks_exact(count));
    let first = usize::from(is_odd);
    for (index, row) in low.enumerate() {
        plane[(index * 2 + first) * row_len + x..][..count].copy_from_slice(row);
    }
    for (index, row) in high.enumerate() {
        plane[(index * 2 + 1 - first) * row_len + x..][..count].copy_from_slice(row);
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// The forward reversible transform of one line, by the standard's
    /// equations with places mirrored at the ends.
    fn split(line: &[i32], is_odd: bool) -> Vec<i32> {
        let start = i64::from(is_odd);
        let last = line.len() as i64 - 1;
        let mirror = |at: i64| (last - (last - at.rem_euclid(2 * last)).abs()) as usize;
        let value = |place: i64| line[mirror(place - start)];
        let high = |place: i64| value(place) - (value(place - 1) + value(place + 1)).div_euclid(2);
        let low = |place: i64| value(place) + (high(place - 1) + high(place + 1) + 2).div_euclid(4);
        let places = || start..start + line.len() as i64;
        let lows = places().filter(|place| place % 2 == 0).map(low);
        lows.chain(places().filter(|place| place % 2 != 0).map(high)).collect()
    }

    #[test]
    fn test_joining_undoes_splitting_at_any_length_and_start() {
        for len in 2..40 {
            for is_odd in [false, true] {
                let line: Vec<i32> = (0..len).map(|x| x * 7919 % 256 - 100).collect();
                let mut rows = split(&line, is_odd);
                join_rows(std::iter::once(&mut rows[..]), is_odd, &mut Vec::new());
                assert_eq!(rows, line, "{len} across from {is_odd}");
                // Three columns the same, in rows of five.
                let coded = split(&line, is_odd);
                let mut plane: Vec<i32> = coded.iter().flat_map(|&value| [0, value, value, value, 0]).collect();
                join_columns(&mut plane, 5, 1, 3, line.len(), is_odd, &mut Vec::new());
                let joined: Vec<i32> = line.iter().flat_map(|&value| [0, value, value, value, 0]).collect();
                assert_eq!(plane, joined, "{len} down from {is_odd}");
            }
        }
    }

    #[test]
    fn test_flat_irreversible_lines_stay_flat() {
        // The low band's gain is one, so its values are the image's own.
        for is_odd in [false, true] {
            let mut line = vec![0.0_f32; 21];
            line[..low_count(21, is_odd)].fill(80.0);
            join_rows(std::iter::once(&mut line[..]), is_odd, &mut Vec::new());
            assert!(line.iter().all(|value| (value - 80.0).abs() < 1e-3), "{line:?}");
        }
    }
}
