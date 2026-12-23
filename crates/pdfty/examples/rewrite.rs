//! Rewrites a PDF: `rewrite <input> <output> <full|compact|incremental>`.
//!
//! `full` rewrites every reachable object, `compact` also packs objects into
//! object streams and compresses streams, and `incremental` appends an
//! unchanged copy of the catalog, to exercise the incremental writer.

use std::env;
use std::fs;
use std::process::ExitCode;

use pdfty::Object;
use pdfty::model::pages;
use pdfty::write::{SaveMode, SaveOptions, save};
use pdfty::{FileSource, OpenOptions, Result, Store};

fn main() -> Result<ExitCode> {
    let args: Vec<String> = env::args().collect();
    let [_, input, output, mode] = &args[..] else {
        eprintln!("usage: rewrite <input> <output> <full|compact|incremental>");
        return Ok(ExitCode::FAILURE);
    };
    let mut store = Store::open(FileSource::open(input)?, OpenOptions::default())?;
    let (mode, options) = match mode.as_str() {
        "full" => (SaveMode::FullRewrite, SaveOptions::default()),
        "compact" => {
            (SaveMode::FullRewrite, SaveOptions::default().with_compress_streams(true).with_object_streams(true))
        }
        "incremental" => {
            if let Some(root) = store.trailer().get(b"Root").and_then(Object::as_reference) {
                let catalog = store.get(root)?.as_ref().clone();
                store.update(root, catalog);
            }
            (SaveMode::Incremental, SaveOptions::default())
        }
        other => {
            eprintln!("unknown mode {other}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let saved = save(&store, mode, &options)?;
    fs::write(output, saved)?;
    println!("pages: {}, warnings: {}", pages(&store)?.len(), store.warnings().len());
    Ok(ExitCode::SUCCESS)
}
