//! The `pdfty` command: inspect, check, rewrite, encrypt, merge and split PDFs.

mod page_range;

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use pdfty::model::{append_pages, extract_pages, pages, reorder_pages, set_rotation};
use pdfty::write::{Encryption, EncryptionAlgorithm, Permissions, SaveMode, SaveOptions, save};
use pdfty::{FileSource, Limits, OpenOptions, Store};

use crate::page_range::parse_page_ranges;

// ========================================================================
// Data Structures
// ========================================================================

/// Inspect, check, rewrite, merge and split PDF files.
#[derive(Debug, Parser)]
#[command(name = "pdfty", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Read every object and page and report what had to be repaired.
    Check(CheckArgs),
    /// Write a decrypted copy of an encrypted file.
    Decrypt(RewriteArgs),
    /// Write a password-encrypted copy of a file.
    Encrypt(EncryptArgs),
    /// Print the version, page count, page sizes and encryption of a file.
    Inspect(InputArgs),
    /// Join files into one, in the order given.
    Merge(MergeArgs),
    /// Rewrite a file, keeping only the reachable objects.
    Rewrite(RewriteArgs),
    /// Rotate pages, saving the change as an incremental update.
    Rotate(RotateArgs),
    /// Write a file with only the selected pages, in the order given.
    Select(SelectArgs),
    /// Write each selected range of pages to its own file.
    Split(SplitArgs),
}

#[derive(Debug, Args)]
struct InputArgs {
    /// The file to read.
    input: PathBuf,
    /// The user or owner password, for an encrypted file.
    #[arg(long)]
    password: Option<String>,
}

#[derive(Debug, Args)]
struct CheckArgs {
    #[command(flatten)]
    input: InputArgs,
    /// Treat every repair as an error.
    #[arg(long)]
    strict: bool,
}

#[derive(Debug, Args)]
struct RewriteArgs {
    #[command(flatten)]
    input: InputArgs,
    /// Where to write the result.
    output: PathBuf,
    /// Pack objects into object streams and compress streams (PDF 1.5).
    #[arg(long)]
    compact: bool,
}

#[derive(Debug, Args)]
struct EncryptArgs {
    #[command(flatten)]
    rewrite: RewriteArgs,
    /// The password that opens the file with the permissions below; empty
    /// opens it without a password.
    #[arg(long, default_value = "")]
    user_password: String,
    /// The password that opens the file with every permission.
    #[arg(long)]
    owner_password: String,
    /// The cipher.
    #[arg(long, value_enum, default_value_t = Cipher::Aes256)]
    cipher: Cipher,
    /// Permissions to withhold from the user password, separated by commas.
    #[arg(long, value_enum, value_delimiter = ',')]
    deny: Vec<Permission>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Cipher {
    /// AES-128, for readers older than PDF 1.7.
    Aes128,
    /// AES-256.
    Aes256,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Permission {
    /// Extracting text for accessibility.
    Accessibility,
    /// Adding annotations and filling forms.
    Annotate,
    /// Inserting, rotating and deleting pages.
    Assemble,
    /// Copying text and graphics.
    Copy,
    /// Filling form fields.
    Forms,
    /// Other changes.
    Modify,
    /// Printing.
    Print,
    /// Printing at full quality.
    PrintHigh,
}

#[derive(Debug, Args)]
struct MergeArgs {
    /// Where to write the result.
    output: PathBuf,
    /// The files to join.
    #[arg(required = true, num_args = 2..)]
    inputs: Vec<PathBuf>,
    /// Pack objects into object streams and compress streams (PDF 1.5).
    #[arg(long)]
    compact: bool,
}

#[derive(Debug, Args)]
struct RotateArgs {
    #[command(flatten)]
    input: InputArgs,
    /// Where to write the result.
    output: PathBuf,
    /// The pages to rotate, such as `1-3,5`.
    #[arg(long, default_value = "1-")]
    pages: String,
    /// The new rotation: 0, 90, 180 or 270.
    #[arg(long)]
    degrees: u16,
}

#[derive(Debug, Args)]
struct SelectArgs {
    #[command(flatten)]
    input: InputArgs,
    /// Where to write the result.
    output: PathBuf,
    /// The pages to keep, in order, such as `3,1-2`.
    #[arg(long)]
    pages: String,
}

#[derive(Debug, Args)]
struct SplitArgs {
    #[command(flatten)]
    input: InputArgs,
    /// The directory to write the parts into.
    output_dir: PathBuf,
    /// The ranges, one file each, separated by `;`, such as `1-3;4-`.
    /// Without it, each page becomes its own file.
    #[arg(long)]
    ranges: Option<String>,
}

// ========================================================================
// Commands
// ========================================================================

fn main() -> Result<ExitCode> {
    match run(Cli::parse().command) {
        // A reader such as `head` closed the pipe; the output it wanted was written.
        Err(error) if is_broken_pipe(&error) => Ok(ExitCode::SUCCESS),
        result => result,
    }
}

fn is_broken_pipe(error: &anyhow::Error) -> bool {
    error.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe)
}

fn run(command: Command) -> Result<ExitCode> {
    match command {
        Command::Check(args) => check(&args),
        Command::Decrypt(args) | Command::Rewrite(args) => rewrite(&args),
        Command::Encrypt(args) => encrypt(&args),
        Command::Inspect(args) => inspect(&args),
        Command::Merge(args) => merge(&args),
        Command::Rotate(args) => rotate(&args),
        Command::Select(args) => select(&args),
        Command::Split(args) => split(&args),
    }
}

fn open(input: &InputArgs, strict: bool) -> Result<Store> {
    let source = FileSource::open(&input.input).with_context(|| format!("cannot open {}", input.input.display()))?;
    let options =
        OpenOptions::default().with_password(input.password.clone().map(String::into_bytes)).with_strict(strict);
    Store::open(source, options).with_context(|| format!("cannot read {}", input.input.display()))
}

fn write_output(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).with_context(|| format!("cannot write {}", path.display()))
}

fn save_options(compact: bool) -> SaveOptions {
    SaveOptions::default().with_compress_streams(compact).with_object_streams(compact)
}

fn inspect(args: &InputArgs) -> Result<ExitCode> {
    let mut out = io::stdout().lock();
    let store = open(args, false)?;
    let pages = pages(&store)?;
    writeln!(out, "pages: {}", pages.len())?;
    writeln!(out, "objects: {}", store.object_ids().len())?;
    writeln!(out, "encrypted: {}", if store.is_encrypted() { "yes" } else { "no" })?;
    for (index, page) in pages.iter().enumerate() {
        let media = page.media_box(&store)?;
        writeln!(
            out,
            "page {}: {} x {} pt, rotated {}",
            index + 1,
            media.width(),
            media.height(),
            page.rotation(&store)?
        )?;
    }
    for warning in store.warnings() {
        writeln!(out, "warning: {warning}")?;
    }
    Ok(ExitCode::SUCCESS)
}

fn check(args: &CheckArgs) -> Result<ExitCode> {
    let mut out = io::stdout().lock();
    let store = open(&args.input, args.strict)?;
    let mut errors = 0_usize;
    for id in store.object_ids() {
        if let Err(error) = store.get(id) {
            writeln!(out, "error: object {id}: {error}")?;
            errors += 1;
        }
    }
    match pages(&store) {
        Ok(pages) => {
            for (index, page) in pages.iter().enumerate() {
                if let Err(error) = page.media_box(&store) {
                    writeln!(out, "error: page {}: {error}", index + 1)?;
                    errors += 1;
                }
            }
            writeln!(out, "pages: {}", pages.len())?;
        }
        Err(error) => {
            writeln!(out, "error: page tree: {error}")?;
            errors += 1;
        }
    }
    let warnings = store.warnings();
    for warning in &warnings {
        writeln!(out, "warning: {warning}")?;
    }
    writeln!(out, "{} errors, {} warnings", errors, warnings.len())?;
    Ok(if errors == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn rewrite(args: &RewriteArgs) -> Result<ExitCode> {
    let store = open(&args.input, false)?;
    write_output(&args.output, &save(&store, SaveMode::FullRewrite, &save_options(args.compact))?)?;
    Ok(ExitCode::SUCCESS)
}

fn encrypt(args: &EncryptArgs) -> Result<ExitCode> {
    if args.owner_password.is_empty() {
        bail!("an empty owner password would let anyone lift the permissions");
    }
    let store = open(&args.rewrite.input, false)?;
    let mut permissions = Permissions::default();
    for permission in &args.deny {
        let flag = match permission {
            Permission::Accessibility => &mut permissions.extract_for_accessibility,
            Permission::Annotate => &mut permissions.annotate,
            Permission::Assemble => &mut permissions.assemble,
            Permission::Copy => &mut permissions.copy,
            Permission::Forms => &mut permissions.fill_forms,
            Permission::Modify => &mut permissions.modify,
            Permission::Print => &mut permissions.print,
            Permission::PrintHigh => &mut permissions.print_high_quality,
        };
        *flag = false;
    }
    let algorithm = match args.cipher {
        Cipher::Aes128 => EncryptionAlgorithm::Aes128,
        Cipher::Aes256 => EncryptionAlgorithm::Aes256,
    };
    let encryption =
        Encryption::new(algorithm, args.user_password.clone().into_bytes(), args.owner_password.clone().into_bytes())
            .with_permissions(permissions);
    let options = save_options(args.rewrite.compact).with_encryption(Some(encryption));
    write_output(&args.rewrite.output, &save(&store, SaveMode::FullRewrite, &options)?)?;
    Ok(ExitCode::SUCCESS)
}

fn merge(args: &MergeArgs) -> Result<ExitCode> {
    let mut target = Store::new(Limits::default());
    for path in &args.inputs {
        let source = open(&InputArgs { input: path.clone(), password: None }, false)?;
        let count = pages(&source)?.len();
        append_pages(&mut target, &source, &(0..count).collect::<Vec<_>>())
            .with_context(|| format!("cannot copy the pages of {}", path.display()))?;
    }
    write_output(&args.output, &save(&target, SaveMode::FullRewrite, &save_options(args.compact))?)?;
    Ok(ExitCode::SUCCESS)
}

fn rotate(args: &RotateArgs) -> Result<ExitCode> {
    let mut store = open(&args.input, false)?;
    let count = pages(&store)?.len();
    for index in parse_page_ranges(&args.pages, count)? {
        set_rotation(&mut store, index, args.degrees)?;
    }
    write_output(&args.output, &save(&store, SaveMode::Incremental, &SaveOptions::default())?)?;
    Ok(ExitCode::SUCCESS)
}

fn select(args: &SelectArgs) -> Result<ExitCode> {
    let mut store = open(&args.input, false)?;
    let order = parse_page_ranges(&args.pages, pages(&store)?.len())?;
    reorder_pages(&mut store, &order)?;
    write_output(&args.output, &save(&store, SaveMode::FullRewrite, &SaveOptions::default())?)?;
    Ok(ExitCode::SUCCESS)
}

fn split(args: &SplitArgs) -> Result<ExitCode> {
    let mut out = io::stdout().lock();
    let store = open(&args.input, false)?;
    let count = pages(&store)?.len();
    let parts: Vec<Vec<usize>> = match &args.ranges {
        Some(ranges) => ranges.split(';').map(|range| parse_page_ranges(range, count)).collect::<Result<_>>()?,
        None => (0..count).map(|index| vec![index]).collect(),
    };
    if parts.is_empty() {
        bail!("the file has no pages to split");
    }
    fs::create_dir_all(&args.output_dir)?;
    let stem = args.input.input.file_stem().map_or_else(|| "part".into(), |stem| stem.to_string_lossy().into_owned());
    for (number, indices) in parts.iter().enumerate() {
        let part = extract_pages(&store, indices)?;
        let path = args.output_dir.join(format!("{stem}-{}.pdf", number + 1));
        write_output(&path, &save(&part, SaveMode::FullRewrite, &SaveOptions::default())?)?;
        writeln!(out, "{}", path.display())?;
    }
    Ok(ExitCode::SUCCESS)
}
