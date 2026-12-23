//! The nightly gate: one run's summary against the last release's, failing
//! on a drop of more than the tolerance in any measure.
//!
//! The summary files are what [`crate::report`] writes beside the tables:
//! one line per task, crate and measure, as `task<TAB>crate<TAB>measure<TAB>value`.
//! A share, such as the pages that match a reference, is two measures,
//! `<name>_num` and `<name>_den`, compared as the ratio of the two. A share
//! may not drop; a count of crashes or timeouts may not rise at all; a time
//! or a memory peak may not rise by more than the tolerance.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

// ========================================================================
// Constants
// ========================================================================

/// The default tolerance: a change of five percent.
pub(crate) const DEFAULT_TOLERANCE: f64 = 0.05;
/// Measures that count failures, where any rise is a drop.
const FAILURE_MEASURES: [&str; 2] = ["crashes", "timeouts"];
/// Measures of speed, memory and bytes read, which may rise by the
/// tolerance only.
const COST_MEASURES: [&str; 4] = ["median_ms", "p95_ms", "median_peak_mb", "read_percent"];
const FIELDS: usize = 4;

// ========================================================================
// Data Structures
// ========================================================================

/// The measures of one run, by task and crate.
#[derive(Debug, Default)]
pub(crate) struct Summary {
    measures: BTreeMap<(String, String), BTreeMap<String, f64>>,
}

/// How one measure changed.
#[derive(Clone, Debug)]
pub(crate) struct Change {
    pub(crate) baseline: Option<f64>,
    pub(crate) current: Option<f64>,
    pub(crate) fails: bool,
    pub(crate) measure: String,
}

/// One task and crate's changes.
#[derive(Clone, Debug)]
pub(crate) struct Compared {
    pub(crate) changes: Vec<Change>,
    pub(crate) task: String,
    pub(crate) crate_: String,
}

// ========================================================================
// Summary
// ========================================================================

impl Summary {
    /// Reads a summary file.
    pub(crate) fn read(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        let mut measures: BTreeMap<(String, String), BTreeMap<String, f64>> = BTreeMap::new();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            let Some([task, rival, measure, value]) = <[&str; FIELDS]>::try_from(fields.as_slice()).ok() else {
                bail!("{}:{} is not task, crate, measure and value", path.display(), index + 1);
            };
            let value: f64 =
                value.parse().with_context(|| format!("{}:{}: {value} is not a number", path.display(), index + 1))?;
            measures.entry((task.to_owned(), rival.to_owned())).or_default().insert(measure.to_owned(), value);
        }
        Ok(Self { measures })
    }
}

// ========================================================================
// Gate
// ========================================================================

/// Compares `current` with `baseline`; the rows that changed, with the ones
/// that fail marked. A task or crate only in one file is not compared: the
/// file sets are fixed, so a missing row means a run did not finish, which
/// `compare` reports on its own.
pub(crate) fn compare(current: &Summary, baseline: &Summary, tolerance: f64) -> Vec<Compared> {
    let mut rows = Vec::new();
    for ((task, rival), measures) in &current.measures {
        let Some(base) = baseline.measures.get(&(task.clone(), rival.clone())) else { continue };
        let mut changes = Vec::new();
        let names: std::collections::BTreeSet<&str> =
            measures.keys().map(String::as_str).chain(base.keys().map(String::as_str)).collect();
        for name in names {
            if name.ends_with("_den") {
                continue;
            }
            let (now, was) = (measures.get(name), base.get(name));
            let Some((now, was)) = now.zip(was) else { continue };
            let (now, was) = match name.strip_suffix("_num") {
                Some(share) => {
                    let (Some(now_den), Some(was_den)) =
                        (measures.get(&format!("{share}_den")), base.get(&format!("{share}_den")))
                    else {
                        continue;
                    };
                    let ratio = |num: f64, den: f64| (den > 0.0).then_some(num / den);
                    let (Some(now), Some(was)) = (ratio(*now, *now_den), ratio(*was, *was_den)) else { continue };
                    (now, was)
                }
                None => (*now, *was),
            };
            let fails = if FAILURE_MEASURES.contains(&name) {
                now > was
            } else if COST_MEASURES.contains(&name) {
                now > was * (1.0 + tolerance)
            } else {
                was - now > tolerance * was
            };
            changes.push(Change { baseline: Some(was), current: Some(now), fails, measure: name.to_owned() });
        }
        rows.push(Compared { changes, task: task.clone(), crate_: rival.clone() });
    }
    rows
}

/// The gate's report as Markdown, failing rows first.
pub(crate) fn markdown(rows: &[Compared], tolerance: f64, current: &Path, baseline: &Path) -> String {
    let failures: Vec<(&Compared, &Change)> = rows
        .iter()
        .flat_map(|row| row.changes.iter().filter(|change| change.fails).map(move |change| (row, change)))
        .collect();
    let mut out = format!(
        "# Gate\n\n{} against {}, tolerance {:.0}%. {} measures compared, {} fail.\n",
        current.display(),
        baseline.display(),
        tolerance * 100.0,
        rows.iter().map(|row| row.changes.len()).sum::<usize>(),
        failures.len()
    );
    if failures.is_empty() {
        out.push_str("\nNo measure dropped.\n");
        return out;
    }
    out.push_str("\n| Task | Crate | Measure | Last release | Now |\n|---|---|---|---|---|\n");
    for (row, change) in &failures {
        let show = |value: Option<f64>| value.map_or_else(|| "-".to_owned(), |value| format!("{value:.4}"));
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            row.task,
            row.crate_,
            change.measure,
            show(change.baseline),
            show(change.current)
        ));
    }
    out
}
