//! Development tasks: the comparison of pdfty with other Rust PDF crates,
//! and the gate on its results.
//!
//! `cargo pdfty-bench compare <dir>` runs every crate on every PDF in `<dir>`: the
//! first, middle and last page of each file drawn, and the files opened,
//! rewritten, decrypted, saved incrementally, merged and split. Each run of
//! one task on one file happens in a child process under the same memory cap
//! and time limit for every crate, so a panic, an abort, a hang or a blowup
//! is recorded as that crate's result and never stops the run. MuPDF and
//! PDFium judge the drawings, MuPDF the pages, qpdf the structure of what
//! was written; every tool that is missing is named in the report.
//!
//! `cargo pdfty-bench gate <now.summary> <release.summary>` holds a run against
//! the last release's and fails on a drop of more than the tolerance.
//!
//! `cargo pdfty-bench make-corpus <dir>` writes the generated performance and
//! hostile sets the comparison runs on.

// pdf 0.10's nested types need a deeper limit to prove they are Send and Sync.
#![recursion_limit = "256"]

mod accepted;
mod child;
mod corpus;
mod gate;
mod passwords;
mod pixels;
mod references;
mod report;
mod rivals;
mod tags;
mod text;
mod tools;
mod truth;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};

use crate::accepted::AcceptedList;
use crate::child::{Caps, ChildEnd, run_capped};
use crate::corpus::{CORPUS_PASSWORD, make_corpus};
use crate::gate::{DEFAULT_TOLERANCE, Summary};
use crate::passwords::opening_password;
use crate::pixels::{Bitmap, MATCH_SHARE};
use crate::references::{Reference, Renderer, mupdf_pages, mupdf_size, qpdf_check, sampled_pages, sizes_agree};
use crate::report::{ReportSettings, RunRecord, RunResult, write_report};
use crate::rivals::{Job, Rival, Task};
use crate::tags::{Tag, parse_list};
use crate::text::{TextSettings, compare_text};
use crate::tools::Tools;

// ========================================================================
// Constants
// ========================================================================

const DEFAULT_MEMORY_MB: u64 = 1024;
/// Measured runs per task, file and page, after the warm-up.
const DEFAULT_RUNS: usize = 5;
const DEFAULT_TIMEOUT_SECONDS: u64 = 30;
/// Runs before the measured ones, whose time is dropped.
const DEFAULT_WARMUP: usize = 1;
/// Where the accepted differences live.
const DEFAULT_ACCEPTED: &str = "crates/pdfty-bench/accepted-differences.txt";
/// Where the text ground truth lives.
const DEFAULT_TRUTH: &str = "crates/pdfty-bench/text-truth";
/// Where the corpora the truth's files are under live.
const DEFAULT_CORPORA: &str = "crates/pdfty-bench/corpora";
/// Where the reports go, one directory per version.
const RESULTS_DIR: &str = "crates/pdfty-bench/results";
/// The name of the text comparison's report.
const TEXT_REPORT: &str = "text.md";
/// The workspace manifest, for the version that names the results directory.
const WORKSPACE_MANIFEST: &str = "../../Cargo.toml";
const NO_PAGE: Option<usize> = None;
/// Where Linux distributions install URW's base 35 fonts.
const URW_FONTS: &str = "/usr/share/fonts/opentype/urw-base35";

// ========================================================================
// Data Structures
// ========================================================================

#[derive(Debug, Parser)]
#[command(name = "pdfty-bench")]
struct Cli {
    #[command(subcommand)]
    command: BenchCommand,
}

#[derive(Debug, Subcommand)]
enum BenchCommand {
    /// Compare the crates on every PDF in a directory.
    Compare(CompareArgs),
    /// Hold one run's summary against another's; the nightly gate.
    Gate(GateArgs),
    /// Write the generated performance and hostile sets into a directory.
    MakeCorpus(MakeCorpusArgs),
    /// Score text extraction on the hand-checked pages of the text truth.
    Text(TextArgs),
    /// Run one task of one crate on one file; used by `compare`.
    #[command(hide = true)]
    RunOne(RunOneArgs),
}

#[derive(Debug, Args)]
struct CompareArgs {
    /// The directory of PDF files, searched recursively.
    corpus: PathBuf,
    /// The crates to run; all of them by default.
    #[arg(long, value_enum)]
    rival: Vec<Rival>,
    /// The tasks to run; all of them by default.
    #[arg(long, value_enum)]
    task: Vec<Task>,
    /// Measured runs per task, file and page; the median time is reported.
    #[arg(long, default_value_t = DEFAULT_RUNS)]
    runs: usize,
    /// Runs before the measured ones, whose time is dropped.
    #[arg(long, default_value_t = DEFAULT_WARMUP)]
    warmup: usize,
    /// The time limit of one run, in seconds.
    #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECONDS)]
    timeout: u64,
    /// The memory cap of one run, in MiB.
    #[arg(long, default_value_t = DEFAULT_MEMORY_MB)]
    memory_mb: u64,
    /// Where to write the report; `crates/pdfty-bench/results/<version>` by default.
    #[arg(long)]
    out: Option<PathBuf>,
    /// The name of the report files.
    #[arg(long, default_value = "local")]
    label: String,
    /// The password every crate and reference opens encrypted files with when
    /// the corpus's `passwords.tsv` names none: the generated corpus's by default.
    /// The empty password is tried last.
    #[arg(long, default_value_t = CORPUS_PASSWORD.to_owned())]
    password: String,
    /// The file the merge task appends to every file.
    #[arg(long)]
    partner: Option<PathBuf>,
    /// The accepted differences, by file and page; `crates/pdfty-bench/accepted-differences.txt` by default.
    #[arg(long, default_value = DEFAULT_ACCEPTED)]
    accepted: PathBuf,
    /// The first files only, by count; every file by default.
    #[arg(long)]
    limit: Option<usize>,
    /// MuPDF's `mutool`, when not on the `PATH`.
    #[arg(long)]
    mupdf: Option<PathBuf>,
    /// qpdf, when not on the `PATH`.
    #[arg(long)]
    qpdf: Option<PathBuf>,
    /// The `python3` that has `pypdfium2`, when not on the `PATH`.
    #[arg(long)]
    python: Option<PathBuf>,
    /// URW's base 35 fonts, which MuPDF draws missing fonts with: a page
    /// that fails with a substitute font is drawn again with them, for the
    /// score with MuPDF's fonts. Found in the usual Linux place when not given.
    #[arg(long)]
    reference_fonts: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct GateArgs {
    /// The summary of the run to judge.
    current: PathBuf,
    /// The summary of the last release.
    baseline: PathBuf,
    /// The change in any measure that fails the gate; five percent by default.
    #[arg(long)]
    tolerance: Option<f64>,
    /// Where to write the gate's report as well as printing it.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct MakeCorpusArgs {
    /// The directory to write `performance/` and `hostile/` into.
    out: PathBuf,
}

#[derive(Debug, Args)]
struct TextArgs {
    /// The truth set's directory.
    #[arg(long, default_value = DEFAULT_TRUTH)]
    truth: PathBuf,
    /// The directory the truth's files are listed under.
    #[arg(long, default_value = DEFAULT_CORPORA)]
    corpora: PathBuf,
    /// The time limit of one extraction, in seconds.
    #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECONDS)]
    timeout: u64,
    /// The memory cap of one extraction, in MiB.
    #[arg(long, default_value_t = DEFAULT_MEMORY_MB)]
    memory_mb: u64,
    /// Where to write the report; `crates/pdfty-bench/results/<version>` by default.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Poppler's `pdftotext`, when not on the `PATH`.
    #[arg(long)]
    pdftotext: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct RunOneArgs {
    #[arg(long, value_enum)]
    rival: Rival,
    #[arg(long, value_enum)]
    task: Task,
    #[arg(long)]
    file: PathBuf,
    /// The page to draw, from 0.
    #[arg(long, default_value_t = 0)]
    page: usize,
    /// Where the output is written.
    #[arg(long)]
    output: PathBuf,
    #[arg(long)]
    partner: Option<PathBuf>,
    #[arg(long, default_value = "")]
    password: String,
    /// URW's base 35 fonts, to draw missing fonts with as MuPDF does.
    #[arg(long)]
    fonts: Option<PathBuf>,
}

/// One task of one file, as a child runs it.
struct ChildJob<'a> {
    file: &'a Path,
    /// URW's fonts, for drawing with MuPDF's fonts.
    fonts: Option<&'a Path>,
    output: &'a Path,
    page: Option<usize>,
    password: &'a str,
    rival: Rival,
    task: Task,
}

/// What a child printed, read into a result.
struct ChildRun {
    result: RunResult,
    stdout: String,
}

// ========================================================================
// Commands
// ========================================================================

fn main() -> Result<ExitCode> {
    match Cli::parse().command {
        BenchCommand::Compare(args) => compare(&args),
        BenchCommand::Gate(args) => gate(&args),
        BenchCommand::MakeCorpus(args) => {
            make_corpus(&args.out)?;
            Ok(ExitCode::SUCCESS)
        }
        BenchCommand::RunOne(args) => run_one(&args),
        BenchCommand::Text(args) => text(&args),
    }
}

/// Runs in the child: does the task once and prints one result line.
fn run_one(args: &RunOneArgs) -> Result<ExitCode> {
    let job = Job {
        file: &args.file,
        fonts: args.fonts.as_deref(),
        page: args.page,
        partner: args.partner.as_deref(),
        password: &args.password,
    };
    let started = Instant::now();
    let outcome = args.rival.run(args.task, &job);
    let millis = started.elapsed().as_secs_f64() * 1000.0;
    let peak_kb = peak_memory_kb();
    match outcome {
        Ok(outcome) => {
            match outcome {
                rivals::Outcome::Pages(pages) => {
                    let bytes_read = pages.bytes_read.map_or_else(|| "-".to_owned(), |bytes| bytes.to_string());
                    println!(
                        "ok {millis} {peak_kb} pages {} {} {} {bytes_read}",
                        pages.count, pages.first_width, pages.first_height
                    );
                }
                rivals::Outcome::Rendered(bitmap) => {
                    fs::write(&args.output, bitmap.to_ppm())?;
                    println!("ok {millis} {peak_kb} rendered");
                }
                rivals::Outcome::Written(written) => {
                    fs::write(&args.output, &written.bytes)?;
                    println!("ok {millis} {peak_kb} written {} {}", written.prefix, written.rewrote_repaired);
                }
                rivals::Outcome::Text(text) => {
                    fs::write(&args.output, text)?;
                    println!("ok {millis} {peak_kb} text");
                }
                rivals::Outcome::Tagged(tags) => {
                    let names: Vec<String> = tags.iter().map(|tag| format!("{tag:?}")).collect();
                    println!("ok {millis} {peak_kb} tags {}", names.join(","));
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(error) => {
            println!("error {}", format!("{error:#}").replace('\n', " "));
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The process's peak resident memory, from `/proc`; 0 where it is unknown.
fn peak_memory_kb() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap_or(0)
}

impl CompareArgs {
    fn caps(&self) -> Caps {
        Caps { memory_mb: self.memory_mb, timeout: Duration::from_secs(self.timeout) }
    }
}

fn compare(args: &CompareArgs) -> Result<ExitCode> {
    let mut files = pdf_files(&args.corpus)?;
    if let Some(limit) = args.limit {
        files.truncate(limit);
    }
    if files.is_empty() {
        bail!("no PDF files in {}", args.corpus.display());
    }
    let rivals = if args.rival.is_empty() { Rival::ALL.to_vec() } else { args.rival.clone() };
    let tasks: Vec<Task> = if args.task.is_empty() { Task::ALL.to_vec() } else { args.task.clone() };
    if tasks.contains(&Task::Merge) && args.partner.is_none() {
        bail!("the merge task needs --partner <file>, the file every file is merged with");
    }
    let tools = Tools::discover(args.mupdf.clone(), args.qpdf.clone(), args.python.clone())?;
    let corpus_passwords = passwords::read_corpus(&args.corpus)?;
    let accepted = AcceptedList::load(&args.accepted)?;
    let reference_fonts =
        args.reference_fonts.clone().or_else(|| Some(PathBuf::from(URW_FONTS))).filter(|dir| dir.is_dir());
    let caps = args.caps();
    let scratch = std::env::temp_dir().join(format!("pdfty-bench-compare-{}", std::process::id()));
    fs::create_dir_all(&scratch)?;
    let exe = std::env::current_exe()?;
    let partner_pages = if tasks.contains(&Task::Merge) {
        args.partner.as_ref().and_then(|partner| mupdf_pages(partner, &args.password, caps, &tools.mupdf))
    } else {
        None
    };
    let mut records = Vec::new();
    for (index, file) in files.iter().enumerate() {
        eprintln!("[{}/{}] {}", index + 1, files.len(), file.display());
        // Reports name files relative to the corpus, never by absolute path.
        let name = file.strip_prefix(&args.corpus).unwrap_or(file).to_path_buf();
        let password = opening_password(file, &name.to_string_lossy(), &corpus_passwords, &args.password, caps, &tools);
        let (reference, drawings) = reference_of(file, &password, caps, &tools);
        let tags = tags_of(&exe, file, &password, &reference, args);
        for &rival in &rivals {
            for &task in tasks.iter().filter(|&&task| rival.supports(task)) {
                let pages: Vec<Option<usize>> =
                    if task == Task::Render { sampled(reference.mupdf.pages.unwrap_or(0)) } else { vec![NO_PAGE] };
                for page in pages {
                    let output = scratch.join(format!("{index}-{}-{task:?}-{page:?}.out", rival.arg()));
                    let mut runs = Vec::new();
                    for run in 0..args.warmup + args.runs.max(1) {
                        let child = run_child(
                            &exe,
                            ChildJob { file, fonts: None, output: &output, page, password: &password, rival, task },
                            args.caps(),
                            args.partner.as_deref(),
                        );
                        // A crash or a timeout is the result whatever the
                        // other runs do, so nothing is gained by waiting
                        // for five more.
                        if matches!(child.result, RunResult::Crash | RunResult::Timeout) {
                            runs.clear();
                            runs.push(child.result);
                            break;
                        }
                        if run >= args.warmup {
                            runs.push(child.result);
                        }
                    }
                    let mut result = RunResult::merged(&runs);
                    let judge = Judge {
                        args,
                        drawings: &drawings,
                        partner_pages,
                        password: &password,
                        reference: &reference,
                        tools: &tools,
                    };
                    judge.check(&mut result, task, &output, page);
                    let _ = fs::remove_file(&output);
                    let failing = result.matches() != Some(true);
                    let page_tags = page.and_then(|page| tags.get(&page).cloned()).unwrap_or_default();
                    // Drawn again with MuPDF's own fonts, a page that fails
                    // only by the substitute's design passes.
                    let with_reference_fonts = match &reference_fonts {
                        Some(fonts)
                            if failing
                                && rival == Rival::Pdfty
                                && task == Task::Render
                                && page_tags.contains(&Tag::SubstituteFonts) =>
                        {
                            let job = ChildJob {
                                file,
                                fonts: Some(fonts),
                                output: &output,
                                page,
                                password: &password,
                                rival,
                                task,
                            };
                            let mut redrawn = run_child(&exe, job, args.caps(), None).result;
                            judge.check(&mut redrawn, task, &output, page);
                            let _ = fs::remove_file(&output);
                            redrawn.matches()
                        }
                        Some(_) | None => None,
                    };
                    records.push(RunRecord {
                        accepted: task == Task::Render && failing && accepted.reason(&name, page).is_some(),
                        file: name.clone(),
                        page,
                        reference: reference.clone(),
                        result,
                        rival,
                        tags: page_tags,
                        task,
                        with_reference_fonts,
                    });
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&scratch);
    let settings = ReportSettings {
        accepted,
        label: args.label.clone(),
        memory_mb: args.memory_mb,
        missing: tools.missing(),
        reference_fonts,
        runs: args.runs.max(1),
        timeout: args.timeout,
        tools: tools.describe(),
        warmup: args.warmup,
    };
    let out = args.out.clone().unwrap_or_else(default_results_dir);
    let written = write_report(&out, &records, &rivals, &settings)?;
    println!("{}", written.display());
    Ok(ExitCode::SUCCESS)
}

fn text(args: &TextArgs) -> Result<ExitCode> {
    let exe = std::env::current_exe()?;
    let caps = Caps { memory_mb: args.memory_mb, timeout: Duration::from_secs(args.timeout) };
    let settings =
        TextSettings { caps, corpora: &args.corpora, pdftotext: args.pdftotext.as_deref(), truth: &args.truth };
    let markdown = compare_text(&settings, |rival, file, page| {
        let output = std::env::temp_dir().join(format!("pdfty-bench-text-{}-{}.txt", std::process::id(), rival.arg()));
        let job =
            ChildJob { file, fonts: None, output: &output, page: Some(page), password: "", rival, task: Task::Text };
        let child = run_child(&exe, job, caps, None);
        let text = matches!(child.result, RunResult::Ok(_)).then(|| fs::read_to_string(&output).ok()).flatten();
        let _ = fs::remove_file(&output);
        text
    })?;
    print!("{markdown}");
    let out = args.out.clone().unwrap_or_else(default_results_dir);
    fs::create_dir_all(&out)?;
    fs::write(out.join(TEXT_REPORT), markdown)?;
    Ok(ExitCode::SUCCESS)
}

fn gate(args: &GateArgs) -> Result<ExitCode> {
    let current = Summary::read(&args.current)?;
    let baseline = Summary::read(&args.baseline)?;
    let tolerance = args.tolerance.unwrap_or(DEFAULT_TOLERANCE);
    let rows = gate::compare(&current, &baseline, tolerance);
    let markdown = gate::markdown(&rows, tolerance, &args.current, &args.baseline);
    print!("{markdown}");
    if let Some(out) = &args.out {
        if let Some(dir) = out.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(out, markdown)?;
    }
    let failed = rows.iter().any(|row| row.changes.iter().any(|change| change.fails));
    Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

// ========================================================================
// References
// ========================================================================

/// What the references say of the file, and every page they drew.
fn reference_of(
    file: &Path,
    password: &str,
    caps: Caps,
    tools: &Tools,
) -> (Reference, HashMap<(usize, Renderer), Bitmap>) {
    let mut reference = Reference::new(file, password, caps, tools);
    let mut drawings = HashMap::new();
    for page in sampled_pages(reference.mupdf.pages.unwrap_or(0)) {
        // MuPDF draws first: its pixels are the grid PDFium is held to.
        let mupdf = Renderer::Mupdf.render(file, page, password, None, caps, tools);
        let grid = mupdf.as_ref().map(Bitmap::pixel_size);
        let pdfium = Renderer::Pdfium.render(file, page, password, grid, caps, tools);
        for (renderer, bitmap) in [(Renderer::Mupdf, mupdf), (Renderer::Pdfium, pdfium)] {
            if let Some(bitmap) = bitmap {
                reference.drawn.push((page, renderer));
                drawings.insert((page, renderer), bitmap);
            }
        }
    }
    (reference, drawings)
}

/// The features of every sampled page, read by pdfty's interpreter in a
/// child; a page whose reading failed has none.
fn tags_of(
    exe: &Path,
    file: &Path,
    password: &str,
    reference: &Reference,
    args: &CompareArgs,
) -> HashMap<usize, Vec<Tag>> {
    let mut tags = HashMap::new();
    for page in sampled_pages(reference.mupdf.pages.unwrap_or(0)) {
        let scratch = std::env::temp_dir().join(format!("pdfty-bench-tags-{}-{}.out", std::process::id(), page));
        let child = run_child(
            exe,
            ChildJob {
                file,
                fonts: None,
                output: &scratch,
                page: Some(page),
                password,
                rival: Rival::Pdfty,
                task: Task::Tags,
            },
            args.caps(),
            args.partner.as_deref(),
        );
        let _ = fs::remove_file(&scratch);
        let line = child.stdout.trim();
        if let Some(list) = line.strip_prefix("ok ").and_then(|rest| rest.split_once(" tags ").map(|(_, list)| list)) {
            tags.insert(page, parse_list(list));
        }
    }
    tags
}

/// The pages the comparison draws.
fn sampled(count: usize) -> Vec<Option<usize>> {
    sampled_pages(count).into_iter().map(Some).collect()
}

// ========================================================================
// Checking
// ========================================================================

/// What judges one file's outputs: the references' view of the file and
/// their drawings of it, the partner's pages, the password that opens the
/// file, the tools and the settings.
struct Judge<'a> {
    args: &'a CompareArgs,
    drawings: &'a HashMap<(usize, Renderer), Bitmap>,
    partner_pages: Option<usize>,
    password: &'a str,
    reference: &'a Reference,
    tools: &'a Tools,
}

impl Judge<'_> {
    /// Has the references judge the output of `task`, and notes what they
    /// said.
    fn check(&self, result: &mut RunResult, task: Task, output: &Path, page: Option<usize>) {
        let pages = result.pages();
        let Self { args, drawings, partner_pages, password, reference, tools } = *self;
        let Some(checks) = result.checks_mut() else { return };
        let caps = args.caps();
        match task {
            Task::Render => {
                let Some(ours) = fs::read(output).ok().and_then(|data| Bitmap::from_ppm(&data).ok()) else {
                    return;
                };
                let mut best: Option<f64> = None;
                for (&(_, renderer), bitmap) in drawings.iter().filter(|((drawn, _), _)| Some(*drawn) == page) {
                    let diff = ours.differing_share(bitmap);
                    match renderer {
                        Renderer::Mupdf => checks.diff_mupdf = Some(diff),
                        Renderer::Pdfium => checks.diff_pdfium = Some(diff),
                    }
                    best = best.map_or(Some(diff), |best: f64| Some(best.min(diff)));
                }
                checks.matches = Some(best.is_some_and(|best| best <= MATCH_SHARE));
            }
            Task::Open => {
                let count = pages.map(|pages| pages.count);
                checks.count_ok = Some(count.is_some() && count == reference.mupdf.pages);
                checks.size_ok = Some(false);
                if let Some(pages) = pages
                    && let Some(first) = reference.mupdf.first()
                {
                    checks.size_ok = Some(sizes_agree(first, pages.first_size));
                }
            }
            Task::Decrypt | Task::Incremental | Task::Merge | Task::Rewrite | Task::Split => {
                checks.qpdf = tools.qpdf.as_ref().and_then(|qpdf| qpdf_check(output, password, caps, qpdf));
                let count = reference.mupdf.pages;
                let expected = match task {
                    Task::Merge => count.zip(partner_pages).map(|(a, b)| a + b),
                    Task::Split => Some(1),
                    _ => count,
                };
                // A decrypted file must open with no password at all; the
                // other outputs as their input did.
                let password = if task == Task::Decrypt { String::new() } else { password.to_owned() };
                let found = mupdf_pages(output, &password, caps, &tools.mupdf);
                checks.count_ok = expected.map(|expected| found == Some(expected));
                if task == Task::Decrypt {
                    checks.opens = Some(mupdf_pages(output, "", caps, &tools.mupdf).is_some());
                }
                if task == Task::Split {
                    let middle = reference.mupdf.pages.unwrap_or(0) / 2;
                    let wanted = reference.mupdf.size_of(middle);
                    checks.size_ok = Some(match (wanted, mupdf_size(output, 0, &password, caps, &tools.mupdf)) {
                        (Some(wanted), Some(found)) => sizes_agree(wanted, found),
                        _ => false,
                    });
                }
            }
            Task::Tags | Task::Text => {}
        }
    }
}

/// Runs one task in a child process under the memory cap and time limit.
fn run_child(exe: &Path, job: ChildJob<'_>, caps: Caps, partner: Option<&Path>) -> ChildRun {
    let ChildJob { file, fonts, output, page, password, rival, task } = job;
    let mut command = Command::new(exe);
    command
        .args(["run-one", "--rival", rival.arg(), "--task", task.arg(), "--file"])
        .arg(file)
        .arg("--page")
        .arg(page.unwrap_or(0).to_string())
        .arg("--output")
        .arg(output)
        .arg("--password")
        .arg(password);
    if let Some(partner) = partner {
        command.arg("--partner").arg(partner);
    }
    if let Some(fonts) = fonts {
        command.arg("--fonts").arg(fonts);
    }
    let Ok(finished) = run_capped(&mut command, caps) else {
        return ChildRun { result: RunResult::Crash, stdout: String::new() };
    };
    let result = match finished.end {
        ChildEnd::Exited(success) => RunResult::from_child(success, finished.stdout.trim()),
        // Killed for memory: reported as a crash.
        ChildEnd::OverMemory => RunResult::Crash,
        ChildEnd::TimedOut => RunResult::Timeout,
    };
    ChildRun { result, stdout: finished.stdout }
}

/// `crates/pdfty-bench/results/<version>`, where a run's reports go by default.
fn default_results_dir() -> PathBuf {
    Path::new(RESULTS_DIR).join(workspace_version())
}

/// The version of the workspace, which names the results directory.
fn workspace_version() -> String {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join(WORKSPACE_MANIFEST);
    let text = fs::read_to_string(&manifest).unwrap_or_default();
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("version = "))
        .map(|version| version.trim_matches('"').to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Every `.pdf` file under `dir`, sorted.
fn pdf_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).with_context(|| format!("cannot list {}", dir.display()))? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("pdf")) {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}
