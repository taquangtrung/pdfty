//! Writes a decrypted copy of a PDF: `decrypt <input> <output> [password]`.

use std::env;
use std::fs;
use std::process::ExitCode;

use pdfty::write::{SaveMode, SaveOptions, save};
use pdfty::{FileSource, OpenOptions, Result, Store};

fn main() -> Result<ExitCode> {
    let args: Vec<String> = env::args().collect();
    let (input, output, password) = match &args[..] {
        [_, input, output] => (input, output, None),
        [_, input, output, password] => (input, output, Some(password.clone().into_bytes())),
        _ => {
            eprintln!("usage: decrypt <input> <output> [password]");
            return Ok(ExitCode::FAILURE);
        }
    };
    let store = Store::open(FileSource::open(input)?, OpenOptions::default().with_password(password))?;
    fs::write(output, save(&store, SaveMode::FullRewrite, &SaveOptions::default())?)?;
    Ok(ExitCode::SUCCESS)
}
