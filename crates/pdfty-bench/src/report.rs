//! Results of the comparison: what each run produced and what the
//! references checked of it, and the Markdown report, the JSON lines and
//! the summary the nightly gate reads.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::accepted::AcceptedList;
use crate::pixels::{CHANNEL_TOLERANCE, MATCH_SHARE};
use crate::references::{Check, Reference, Size, sizes_agree};
use crate::rivals::{RENDER_DPI, Rival, Task};
use crate::tags::Tag;

// ========================================================================
// Constants
// ========================================================================

const PERCENTILE_95: f64 = 0.95;
const KB_PER_MB: f64 = 1024.0;

// ========================================================================
// Data Structures
// ========================================================================

/// How one run ended.
#[derive(Clone, Debug)]
pub(crate) enum RunResult {
    /// The child panicked, aborted, or was killed for memory.
    Crash,
    /// The crate returned an error.
    Error(String),
    /// The task finished.
    Ok(OkRun),
    /// The child passed the time limit.
    Timeout,
}

/// What the references made of a run's output, filled in by `compare`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Checks {
    /// Whether MuPDF finds the expected page count in the output.
    pub(crate) count_ok: Option<bool>,
    /// The share of pixels that differ from PDFium's drawing.
    pub(crate) diff_pdfium: Option<f64>,
    /// The share of pixels that differ from MuPDF's drawing.
    pub(crate) diff_mupdf: Option<f64>,
    /// Whether the page matches at least one reference.
    pub(crate) matches: Option<bool>,
    /// Whether MuPDF opens the output with no password.
    pub(crate) opens: Option<bool>,
    /// Whether the input's bytes start the output.
    pub(crate) prefix: Option<bool>,
    /// What `qpdf --check` says of the output.
    pub(crate) qpdf: Option<Check>,
    /// Whether an incremental save became a full rewrite because the file
    /// was repaired on opening.
    pub(crate) rewrote_repaired: Option<bool>,
    /// Whether the page's size agrees with MuPDF's.
    pub(crate) size_ok: Option<bool>,
}

#[derive(Clone, Debug)]
pub(crate) struct OkRun {
    pub(crate) checks: Checks,
    pub(crate) millis: f64,
    /// The page count and the first page's size, of the `open` task.
    pub(crate) pages: Option<PageResult>,
    /// The largest peak over the runs.
    pub(crate) peak_kb: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PageResult {
    /// The bytes the crate read from the file to open it and load its
    /// first page, where the crate's reader says.
    pub(crate) bytes_read: Option<u64>,
    pub(crate) count: usize,
    pub(crate) first_size: Size,
}

/// How the runs were made, for the report's header.
#[derive(Clone, Debug)]
pub(crate) struct ReportSettings {
    pub(crate) accepted: AcceptedList,
    pub(crate) label: String,
    pub(crate) memory_mb: u64,
    pub(crate) missing: Vec<&'static str>,
    /// URW's fonts, when failing substitute-font pages were drawn again
    /// with them.
    pub(crate) reference_fonts: Option<PathBuf>,
    pub(crate) runs: usize,
    pub(crate) timeout: u64,
    pub(crate) tools: Vec<String>,
    pub(crate) warmup: usize,
}

/// One run of one task of one crate on one page of one file.
#[derive(Clone, Debug)]
pub(crate) struct RunRecord {
    /// Whether a failing result is on the accepted-differences list.
    pub(crate) accepted: bool,
    pub(crate) file: PathBuf,
    /// The page drawn, from 0, for the drawing task.
    pub(crate) page: Option<usize>,
    pub(crate) reference: Reference,
    pub(crate) result: RunResult,
    pub(crate) rival: Rival,
    /// The features of the page drawn.
    pub(crate) tags: Vec<Tag>,
    pub(crate) task: Task,
    /// For a failing substitute-font page drawn again with URW's fonts,
    /// whether it then passes.
    pub(crate) with_reference_fonts: Option<bool>,
}

/// The row of one crate in one task's table, with its share measures.
struct Row {
    /// The cells after the crate's name.
    cells: Vec<String>,
    /// Counts for the summary.
    counts: [(&'static str, usize); 4],
    /// Share measures for the summary, each with its numerator.
    measures: Vec<(&'static str, usize)>,
    name: &'static str,
    /// Times, memory and bytes read for the summary.
    times: [(&'static str, Option<f64>); 4],
}

// ========================================================================
// RunResult
// ========================================================================

impl RunResult {
    /// Reads the child's result line: `ok <ms> <peak_kb> pages <count>
    /// <width> <height> <bytes read>`, `ok <ms> <peak_kb> written
    /// <prefix> <rewrote repaired>`, `ok <ms> <peak_kb> rendered`, or
    /// `error <message>`.
    pub(crate) fn from_child(success: bool, line: &str) -> Self {
        if !success || line.is_empty() {
            return Self::Crash;
        }
        if let Some(message) = line.strip_prefix("error ") {
            return Self::Error(message.to_owned());
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let number = |index: usize| fields.get(index).and_then(|field| field.parse::<f64>().ok());
        let (Some(millis), Some(peak_kb)) = (number(1), fields.get(2).and_then(|field| field.parse().ok())) else {
            return Self::Crash;
        };
        let mut checks = Checks::default();
        match fields.get(3) {
            Some(&"pages") => {}
            Some(&"rendered" | &"text") => {}
            Some(&"written") => {
                checks.prefix = Some(fields.get(4).is_some_and(|field| *field == "true"));
                checks.rewrote_repaired = Some(fields.get(5).is_some_and(|field| *field == "true"));
            }
            _ => return Self::Crash,
        }
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a page count")]
        let pages = (fields.get(3) == Some(&"pages")).then(|| PageResult {
            bytes_read: fields.get(7).and_then(|field| field.parse().ok()),
            count: number(4).unwrap_or(0.0) as usize,
            first_size: Size { height: number(6).unwrap_or(0.0), width: number(5).unwrap_or(0.0) },
        });
        Self::Ok(OkRun { checks, millis, pages, peak_kb })
    }

    /// One result out of the measured runs of the same task: the worst end
    /// when one fails, else the median time and the largest peak.
    pub(crate) fn merged(runs: &[Self]) -> Self {
        let Some(first) = runs.first() else { return Self::Crash };
        if runs.iter().any(|run| matches!(run, Self::Crash)) {
            return Self::Crash;
        }
        if runs.iter().any(|run| matches!(run, Self::Timeout)) {
            return Self::Timeout;
        }
        if let Some(Self::Error(message)) = runs.iter().find(|run| matches!(run, Self::Error(_))) {
            return Self::Error(message.clone());
        }
        let Self::Ok(mut run) = first.clone() else { return Self::Crash };
        let mut times: Vec<f64> = runs.iter().filter_map(Self::millis).collect();
        run.millis = percentile(&mut times, 0.5).unwrap_or(run.millis);
        run.peak_kb = runs.iter().filter_map(Self::peak_kb).max().unwrap_or(run.peak_kb);
        Self::Ok(run)
    }

    /// The page count and the first page's size the `open` task read.
    pub(crate) fn pages(&self) -> Option<PageResult> {
        match self {
            Self::Ok(run) => run.pages,
            Self::Crash | Self::Error(_) | Self::Timeout => None,
        }
    }

    /// The checks made of the output, to fill in.
    pub(crate) fn checks_mut(&mut self) -> Option<&mut Checks> {
        match self {
            Self::Ok(run) => Some(&mut run.checks),
            Self::Crash | Self::Error(_) | Self::Timeout => None,
        }
    }

    /// Whether the page matches a reference, when it was drawn.
    pub(crate) fn matches(&self) -> Option<bool> {
        match self {
            Self::Ok(run) => run.checks.matches,
            Self::Crash | Self::Error(_) | Self::Timeout => None,
        }
    }

    fn millis(&self) -> Option<f64> {
        match self {
            Self::Ok(run) => Some(run.millis),
            Self::Crash | Self::Error(_) | Self::Timeout => None,
        }
    }

    fn peak_kb(&self) -> Option<u64> {
        match self {
            Self::Ok(run) => Some(run.peak_kb),
            Self::Crash | Self::Error(_) | Self::Timeout => None,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Crash => "crash",
            Self::Error(_) => "error",
            Self::Ok(_) => "ok",
            Self::Timeout => "timeout",
        }
    }
}

// ========================================================================
// Report
// ========================================================================

/// Writes `<label>.md`, `<label>.jsonl` and `<label>.summary` under `out`;
/// returns the Markdown path.
pub(crate) fn write_report(
    out: &Path,
    records: &[RunRecord],
    rivals: &[Rival],
    settings: &ReportSettings,
) -> Result<PathBuf> {
    fs::create_dir_all(out)?;
    let label = &settings.label;
    let files = distinct(records.iter().map(|record| &record.file));
    let mupdf_opens = files.iter().filter(|file| reference_of(records, file).mupdf.pages.is_some()).count();
    let encrypted = files.iter().filter(|file| reference_of(records, file).mupdf.encrypted == Some(true)).count();
    let qpdf = files.iter().filter_map(|file| reference_of(records, file).qpdf.as_ref()).collect::<Vec<_>>();
    let qpdf_opens = qpdf.iter().filter(|qpdf| qpdf.opens).count();
    let qpdf_clean = qpdf.iter().filter(|qpdf| qpdf.clean).count();

    let mut json = String::new();
    for record in records {
        writeln!(json, "{}", record.json())?;
    }
    fs::write(out.join(format!("{label}.jsonl")), json)?;

    let mut markdown = format!(
        "# Comparison: {label}\n\n{} files, of which MuPDF finds pages in {mupdf_opens} and {encrypted} encrypted. Agreement is with MuPDF, on those files; \"Pages where MuPDF finds none\" counts the others a crate recovers pages from.\n",
        files.len()
    );
    let _ = writeln!(
        markdown,
        "\nEach task runs {runs} time(s) per crate, file and page after {warmup} warm-up run(s), in a child process capped at {memory} MiB and {timeout} s; times are medians and peaks the largest. A crash is a panic, an abort or the memory cap. Judges: {tools}.",
        runs = settings.runs,
        warmup = settings.warmup,
        memory = settings.memory_mb,
        timeout = settings.timeout,
        tools = settings.tools.join(", ")
    );
    for missing in &settings.missing {
        let _ = writeln!(markdown, "\n{missing}.");
    }
    if !qpdf.is_empty() {
        let _ = writeln!(
            markdown,
            "\nqpdf opens {qpdf_opens} of the files without a password, {qpdf_clean} of them with nothing to warn about."
        );
    }
    if settings.accepted.found {
        let _ = writeln!(markdown, "\nAccepted differences: {} entries.", settings.accepted.len());
    } else {
        markdown.push_str("\nAccepted differences: no list was found, so every difference counts.");
    }

    let mut summary = String::new();
    for task in Task::ALL {
        let task_records: Vec<&RunRecord> = records.iter().filter(|record| record.task == task).collect();
        if task_records.is_empty() {
            continue;
        }
        let task_rivals: Vec<Rival> = rivals.iter().copied().filter(|rival| rival.supports(task)).collect();
        markdown.push_str(&task_table(task, &task_records, &task_rivals, records, &mut summary));
    }
    markdown.push_str(&failures_by_feature(records));
    if let Some(fonts) = &settings.reference_fonts {
        markdown.push_str(&reference_fonts_section(records, fonts));
    }
    markdown.push_str(&accepted_section(records, &settings.accepted));

    let path = out.join(format!("{label}.md"));
    fs::write(&path, markdown)?;
    fs::write(out.join(format!("{label}.summary")), summary)?;
    Ok(path)
}

impl RunRecord {
    /// The record as one JSON line.
    fn json(&self) -> String {
        let (millis, peak_kb, message) = match &self.result {
            RunResult::Ok(run) => (run.millis, run.peak_kb, String::new()),
            RunResult::Error(message) => (0.0, 0, message.clone()),
            RunResult::Crash | RunResult::Timeout => (0.0, 0, String::new()),
        };
        let checks = match &self.result {
            RunResult::Ok(run) => run.checks.clone(),
            RunResult::Crash | RunResult::Error(_) | RunResult::Timeout => Checks::default(),
        };
        let number = |value: Option<f64>| value.map_or_else(|| "null".to_owned(), |value| format!("{value:.5}"));
        let flag = |value: Option<bool>| value.map_or_else(|| "null".to_owned(), |value| value.to_string());
        let whole = |value: Option<u64>| value.map_or_else(|| "null".to_owned(), |value| value.to_string());
        let bytes_read = match &self.result {
            RunResult::Ok(run) => run.pages.and_then(|pages| pages.bytes_read),
            RunResult::Crash | RunResult::Error(_) | RunResult::Timeout => None,
        };
        let tags: Vec<String> = self.tags.iter().map(|tag| json_string(tag.name())).collect();
        format!(
            concat!(
                "{{\"file\":{},\"page\":{},\"crate\":{},\"task\":\"{}\",\"result\":\"{}\",\"ms\":{:.3},\"peak_kb\":{},",
                "\"pixels_differing_mupdf\":{},\"pixels_differing_pdfium\":{},\"matches\":{},\"tags\":[{}],",
                "\"valid\":{},\"qpdf_report\":{},\"opens_without_password\":{},\"prefix\":{},\"count_ok\":{},\"size_ok\":{},\"bytes_read\":{},\"accepted\":{},\"with_reference_fonts\":{},\"error\":{}}}"
            ),
            json_string(&self.file.display().to_string()),
            self.page.map_or_else(|| "null".to_owned(), |page| page.to_string()),
            json_string(self.rival.name()),
            self.task.title(),
            self.result.label(),
            millis,
            peak_kb,
            number(checks.diff_mupdf),
            number(checks.diff_pdfium),
            flag(checks.matches),
            tags.join(","),
            flag(checks.qpdf.as_ref().map(|check| check.clean)),
            json_string(&checks.qpdf.map_or_else(String::new, |check| check.report)),
            flag(checks.opens),
            flag(checks.prefix),
            flag(checks.count_ok),
            flag(checks.size_ok),
            whole(bytes_read),
            self.accepted,
            flag(self.with_reference_fonts),
            json_string(&message),
        )
    }
}

/// One task's table, and its lines in the summary.
fn task_table(task: Task, records: &[&RunRecord], rivals: &[Rival], all: &[RunRecord], summary: &mut String) -> String {
    let files = distinct(records.iter().map(|record| &record.file));
    // Only what a reference can judge is in a table: a page no reference
    // drew, or a file MuPDF cannot open, stays in the JSON alone.
    let judged: Vec<&RunRecord> =
        records
            .iter()
            .copied()
            .filter(|record| {
                if task == Task::Render { record.reference.drew(record.page) } else { record.reference.judges(task) }
            })
            .collect();
    let reference_count = judged.iter().map(|record| (&record.file, record.page)).collect::<HashSet<_>>().len();
    let qpdf_count =
        files.iter().filter(|file| reference_of(all, file).qpdf.as_ref().and_then(|qpdf| qpdf.pages).is_some()).count();
    if reference_count == 0 {
        let why = if task == Task::Decrypt { ", and none encrypted" } else { "" };
        return format!("\n## {}\n\nNothing to judge: no file here that MuPDF opens{why}.\n", task.title());
    }
    let mut table = header(task, reference_count, qpdf_count);
    for &rival in rivals {
        let runs: Vec<&&RunRecord> = judged.iter().filter(|record| record.rival == rival).collect();
        let mut row = row_of(task, &runs, reference_count, qpdf_count);
        row.name = rival.name();
        table.push_str(&format!("| {} | {} |\n", row.name, row.cells.join(" | ")));
        for (name, hits) in &row.measures {
            let _ = writeln!(summary, "{}\t{}\t{name}_num\t{hits}", task.title(), rival.name());
            let _ = writeln!(summary, "{}\t{}\t{name}_den\t{reference_count}", task.title(), rival.name());
        }
        for (name, value) in row.counts {
            let _ = writeln!(summary, "{}\t{}\t{name}\t{value}", task.title(), rival.name());
        }
        for (name, value) in row.times {
            let Some(value) = value else { continue };
            let _ = writeln!(summary, "{}\t{}\t{name}\t{value:.3}", task.title(), rival.name());
        }
    }
    table
}

/// The table's title, text and head, its separator row as wide as it.
fn header(task: Task, reference_count: usize, qpdf_count: usize) -> String {
    let mut head = title_and_head(task, reference_count, qpdf_count);
    let columns = head.lines().last().map_or(0, |line| line.matches('|').count().saturating_sub(1));
    if columns > 0 {
        head.push_str(&"|---".repeat(columns));
        head.push_str("|\n");
    }
    head
}

/// The table's title, text and head row.
fn title_and_head(task: Task, reference_count: usize, qpdf_count: usize) -> String {
    let tail = "Errors | Crashes | Timeouts | Median ms | p95 ms | Median peak MB |\n";
    match task {
        Task::Open => format!(
            "\n## Open\n\nAgreement is with MuPDF over {reference_count} files, and with qpdf over the {qpdf_count} it opens. Bytes read is the share of all their bytes, together, that opening them and loading their first pages read from disk, whole blocks counted; `-` where a crate's reader does not say.\n\n| Crate | Opened | Page count agrees | Page count agrees with qpdf | First page size agrees | Pages where MuPDF finds none | Bytes read | {tail}"
        ),
        Task::Render => format!(
            "\n## Draw\n\nThe first, middle and last page of each file at {RENDER_DPI} dpi, opening the file included, over the {reference_count} pages a reference drew. A page matches a reference when at most {:.0}% of its pixels differ by more than {CHANNEL_TOLERANCE} of 255 in a channel, and passes when it matches either.\n\n| Crate | Drawn | Pass | Match MuPDF | Match PDFium | Accepted differences | Fail where a reference draws | {tail}",
            MATCH_SHARE * 100.0
        ),
        Task::Decrypt => format!(
            "\n## Decrypt\n\nThe {reference_count} files MuPDF says are encrypted and opens with the password, each written back unencrypted.\n\n| Crate | Written | Opens with no password | Page count agrees | Valid in qpdf | {tail}"
        ),
        Task::Incremental => format!(
            "\n## Incremental save\n\nOne object changed and saved as an incremental update, over {reference_count} files. A file repaired on opening is written in full instead, by design, since an update would point back at its broken cross-reference data; those are counted apart from the prefix.\n\n| Crate | Written | Original bytes kept as a prefix | Rewritten in full, as repaired | Valid in qpdf | Page count agrees | {tail}"
        ),
        Task::Merge => format!(
            "\n## Merge\n\nEvery page of the partner file appended and the whole written anew, over {reference_count} files.\n\n| Crate | Written | Page count is the sum | Valid in qpdf | {tail}"
        ),
        Task::Rewrite => format!(
            "\n## Full rewrite\n\nOver {reference_count} files.\n\n| Crate | Rewritten | Valid in qpdf | Page count agrees | {tail}"
        ),
        Task::Split => format!(
            "\n## Split\n\nThe middle page of each file written as a document of its own, over {reference_count} files.\n\n| Crate | Written | One page, its size agrees | Valid in qpdf | {tail}"
        ),
        Task::Tags | Task::Text => String::new(),
    }
}

/// One crate's row of one task's table.
fn row_of(task: Task, runs: &[&&RunRecord], reference_count: usize, qpdf_count: usize) -> Row {
    let count = |label: &str| runs.iter().filter(|record| record.result.label() == label).count();
    let checked = |check: fn(&Checks) -> Option<bool>| {
        runs.iter()
            .filter(|record| matches!(&record.result, RunResult::Ok(run) if check(&run.checks) == Some(true)))
            .count()
    };
    let share = |hits: usize| format!("{hits} / {reference_count}");
    let mut times: Vec<f64> = runs.iter().filter_map(|record| record.result.millis()).collect();
    let mut peaks: Vec<f64> = runs
        .iter()
        .filter_map(|record| match &record.result {
            #[expect(clippy::cast_precision_loss, reason = "a memory size")]
            RunResult::Ok(run) => Some(run.peak_kb as f64 / KB_PER_MB),
            RunResult::Crash | RunResult::Error(_) | RunResult::Timeout => None,
        })
        .collect();
    let format_ms = |value: Option<f64>| value.map_or_else(|| "-".to_owned(), |value| format!("{value:.1}"));
    let median_ms = percentile(&mut times, 0.5);
    let p95_ms = percentile(&mut times, PERCENTILE_95);
    let median_peak = percentile(&mut peaks, 0.5);
    let (ok, errors, crashes, timeouts) = (count("ok"), count("error"), count("crash"), count("timeout"));
    let tail = [
        errors.to_string(),
        crashes.to_string(),
        timeouts.to_string(),
        format_ms(median_ms),
        format_ms(p95_ms),
        format_ms(median_peak),
    ];
    let valid = checked(|checks| checks.qpdf.as_ref().map(|check| check.clean));
    let count_ok = checked(|checks| checks.count_ok);
    // The bytes read over all the files read, each with the file's size.
    let (mut read_percent, mut head, mut measures) = (None, Vec::new(), Vec::new());
    match task {
        Task::Open => {
            let pages_of = |record: &&RunRecord| match &record.result {
                RunResult::Ok(run) => run.pages,
                RunResult::Crash | RunResult::Error(_) | RunResult::Timeout => None,
            };
            let count_agrees = runs
                .iter()
                .filter(|record| {
                    pages_of(record).is_some_and(|pages| record.reference.mupdf.pages == Some(pages.count))
                })
                .count();
            let size_agrees = runs
                .iter()
                .filter(|record| {
                    pages_of(record).is_some_and(|pages| {
                        record.reference.mupdf.first().is_some_and(|first| sizes_agree(first, pages.first_size))
                    })
                })
                .count();
            let recovered = runs
                .iter()
                .filter(|record| {
                    record.reference.mupdf.pages.is_none() && pages_of(record).is_some_and(|pages| pages.count > 0)
                })
                .count();
            let qpdf_agrees = runs
                .iter()
                .filter(|record| {
                    record
                        .reference
                        .qpdf
                        .as_ref()
                        .and_then(|qpdf| qpdf.pages)
                        .is_some_and(|pages| pages_of(record).is_some_and(|ours| ours.count == pages))
                })
                .count();
            let qpdf_cell = if qpdf_count == 0 { "n/a".to_owned() } else { format!("{qpdf_agrees} / {qpdf_count}") };
            let (read, size) = runs
                .iter()
                .filter_map(|record| {
                    let bytes = pages_of(record).and_then(|pages| pages.bytes_read)?;
                    Some((bytes, record.reference.size))
                })
                .fold((0_u64, 0_u64), |(read, size), (bytes, file)| (read + bytes, size + file));
            #[expect(clippy::cast_precision_loss, reason = "a share of the files' bytes")]
            let percent = (size > 0).then(|| read as f64 / size as f64 * 100.0);
            read_percent = percent;
            head = vec![
                ok.to_string(),
                share(count_agrees),
                qpdf_cell,
                share(size_agrees),
                recovered.to_string(),
                percent.map_or_else(|| "-".to_owned(), |percent| format!("{percent:.1}%")),
            ];
            measures = vec![("count", count_agrees), ("size", size_agrees)];
        }
        Task::Render => {
            let pass = checked(|checks| checks.matches);
            let mupdf = checked(|checks| checks.diff_mupdf.filter(|&diff| diff <= MATCH_SHARE).map(|_| true));
            let pdfium = checked(|checks| checks.diff_pdfium.filter(|&diff| diff <= MATCH_SHARE).map(|_| true));
            let accepted = runs.iter().filter(|record| record.accepted).count();
            let fails = runs
                .iter()
                .filter(|record| record.reference.drew(record.page) && record.result.matches() != Some(true))
                .count();
            head =
                vec![ok.to_string(), share(pass), share(mupdf), share(pdfium), accepted.to_string(), fails.to_string()];
            measures = vec![("pass", pass), ("fail", fails)];
        }
        Task::Decrypt => {
            let plain = checked(|checks| checks.opens);
            head = vec![ok.to_string(), share(plain), share(count_ok), share(valid)];
            measures = vec![("plain", plain), ("count", count_ok), ("valid", valid)];
        }
        Task::Incremental => {
            let prefix = checked(|checks| checks.prefix);
            let rewrote = checked(|checks| checks.rewrote_repaired);
            head = vec![ok.to_string(), share(prefix), share(rewrote), share(valid), share(count_ok)];
            measures = vec![("prefix", prefix), ("rewrote", rewrote), ("valid", valid), ("count", count_ok)];
        }
        Task::Merge => {
            head = vec![ok.to_string(), share(count_ok), share(valid)];
            measures = vec![("count", count_ok), ("valid", valid)];
        }
        Task::Rewrite => {
            head = vec![ok.to_string(), share(valid), share(count_ok)];
            measures = vec![("valid", valid), ("count", count_ok)];
        }
        Task::Split => {
            let size = checked(|checks| checks.size_ok);
            head = vec![ok.to_string(), share(size), share(valid)];
            measures = vec![("size", size), ("valid", valid), ("count", count_ok)];
        }
        Task::Tags | Task::Text => {}
    }
    let mut cells = head;
    cells.extend(tail);
    Row {
        cells,
        counts: [("ok", ok), ("errors", errors), ("crashes", crashes), ("timeouts", timeouts)],
        measures,
        name: runs.first().map_or("", |record| record.rival.name()),
        times: [
            ("median_ms", median_ms),
            ("p95_ms", p95_ms),
            ("median_peak_mb", median_peak),
            ("read_percent", read_percent.map(|percent| (percent * 1000.0).round() / 1000.0)),
        ],
    }
}

/// The pages that fail, counted by the features on them, per crate that
/// draws: what decides the order of the drawing work.
fn failures_by_feature(records: &[RunRecord]) -> String {
    let drawing: Vec<&RunRecord> = records.iter().filter(|record| record.task == Task::Render).collect();
    if drawing.is_empty() {
        return String::new();
    }
    let passed: HashMap<(&Path, Option<usize>, Rival), bool> = drawing
        .iter()
        .map(|record| ((record.file.as_path(), record.page, record.rival), record.result.matches() == Some(true)))
        .collect();
    let rivals: Vec<Rival> = {
        let mut rivals: Vec<Rival> = drawing.iter().map(|record| record.rival).collect();
        rivals.sort();
        rivals.dedup();
        rivals
    };
    let mut out = String::from(
        "\n## Failing pages by feature\n\nPages that pass no reference, by what the page uses; a page with several features counts under each.\n\n| Feature | Pages with it |",
    );
    for rival in &rivals {
        let _ = write!(out, " {} fails |", rival.name());
    }
    out.push_str("\n|---|---|");
    for _ in &rivals {
        out.push_str("---|");
    }
    out.push('\n');
    let mut rows: Vec<(Tag, usize, Vec<usize>)> = Tag::ALL
        .iter()
        .map(|&tag| {
            let pages: Vec<&RunRecord> = drawing
                .iter()
                .copied()
                .filter(|record| record.rival == Rival::Pdfty && record.tags.contains(&tag))
                .collect();
            let fails = rivals
                .iter()
                .map(|rival| {
                    pages
                        .iter()
                        .filter(|record| {
                            !passed.get(&(record.file.as_path(), record.page, *rival)).copied().unwrap_or(true)
                        })
                        .count()
                })
                .collect();
            (tag, pages.len(), fails)
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.2.first().copied().unwrap_or(0)));
    for (tag, pages, fails) in rows {
        let _ = write!(out, "| {} | {pages} |", tag.name());
        for fails in fails {
            let _ = write!(out, " {fails} |");
        }
        out.push('\n');
    }
    out
}

/// pdfty's drawing score when the pages that fail with a substitute font
/// are drawn with the fonts MuPDF uses, which pdfty cannot bundle.
fn reference_fonts_section(records: &[RunRecord], fonts: &Path) -> String {
    let drawn: Vec<&RunRecord> = records
        .iter()
        .filter(|record| {
            record.task == Task::Render && record.rival == Rival::Pdfty && record.reference.drew(record.page)
        })
        .collect();
    let own = drawn.iter().filter(|record| record.result.matches() == Some(true)).count();
    let redrawn = drawn.iter().filter(|record| record.with_reference_fonts.is_some()).count();
    let rescued = drawn.iter().filter(|record| record.with_reference_fonts == Some(true)).count();
    let percent = |pages: usize| {
        #[expect(clippy::cast_precision_loss, reason = "a share of the pages")]
        let share = pages as f64 / drawn.len().max(1) as f64 * 100.0;
        format!("{pages} / {} ({share:.1}%)", drawn.len())
    };
    format!(
        "\n## With MuPDF's fonts\n\nMuPDF draws a font a file does not embed with URW's base 35 fonts, which pdfty cannot bundle under their AGPL license; it bundles PDFium's Foxit fonts instead. The {redrawn} pdfty pages that fail with a substitute font were drawn again with URW's fonts from `{}`, and {rescued} of them pass. pdfty passes {} with them, against {} with its own.\n",
        fonts.display(),
        percent(own + rescued),
        percent(own),
    )
}

/// The accepted differences that ran, and those that did not or now match.
fn accepted_section(records: &[RunRecord], accepted: &AcceptedList) -> String {
    if accepted.is_empty() {
        return String::new();
    }
    let drawing: Vec<&RunRecord> =
        records.iter().filter(|record| record.task == Task::Render && record.rival == Rival::Pdfty).collect();
    let mut out =
        String::from("\n## Accepted differences\n\n| File | Page | Reason | pdfty now |\n|---|---|---|---|\n");
    for entry in &accepted.entries {
        let pages: Vec<Option<usize>> =
            entry.pages.as_ref().map_or(vec![None], |pages| pages.iter().copied().map(Some).collect());
        for page in pages {
            let ran = drawing
                .iter()
                .find(|record| record.file == entry.file && page.is_none_or(|page| record.page == Some(page)));
            let now = match ran {
                None => "did not run".to_owned(),
                Some(record) if record.result.matches() == Some(true) => "matches: the entry is stale".to_owned(),
                Some(record) if record.accepted => format!("still differs ({})", record.result.label()),
                Some(record) => format!("{} but not accepted for this page", record.result.label()),
            };
            let _ = writeln!(
                out,
                "| {} | {} | {} | {now} |",
                entry.file.display(),
                page.map_or_else(|| "*".to_owned(), |page| page.to_string()),
                entry.reason
            );
        }
    }
    out
}

/// The reference of a file, from any of its records.
fn reference_of<'a>(records: &'a [RunRecord], file: &Path) -> &'a Reference {
    records.iter().find(|record| record.file == file).map_or(&records[0].reference, |record| &record.reference)
}

impl Reference {
    /// Whether a reference drew page `page`.
    pub(crate) fn drew(&self, page: Option<usize>) -> bool {
        self.drawn.iter().any(|&(drawn, _)| Some(drawn) == page)
    }

    /// Whether the file counts in `task`'s tables: MuPDF opens it, and
    /// says it is encrypted for the decrypt task.
    pub(crate) fn judges(&self, task: Task) -> bool {
        self.mupdf.pages.is_some() && (task != Task::Decrypt || self.mupdf.encrypted == Some(true))
    }
}

/// The distinct items of an iterator, in order of first appearance.
fn distinct<'a, T: PartialEq>(items: impl Iterator<Item = &'a T>) -> Vec<&'a T> {
    let mut seen: Vec<&T> = Vec::new();
    for item in items {
        if !seen.contains(&item) {
            seen.push(item);
        }
    }
    seen
}

/// The value at `fraction` of the sorted values, or `None` if there are none.
fn percentile(values: &mut [f64], fraction: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "an index"
    )]
    let index = ((values.len() - 1) as f64 * fraction).round() as usize;
    values.get(index).copied()
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            control if control.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(control));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}
