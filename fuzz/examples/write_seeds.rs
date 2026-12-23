//! Writes the seeds built from the page's layout into `fuzz/seeds`: run it
//! after changing that layout, with `cargo run --example write_seeds` in
//! `fuzz/`.

use std::fs;
use std::io;
use std::path::Path;

use pdfty_fuzz::seeds::built_seeds;

fn main() -> io::Result<()> {
    let seeds = Path::new(env!("CARGO_MANIFEST_DIR")).join("seeds");
    for seed in built_seeds() {
        fs::write(seeds.join(seed.path), seed.data)?;
    }
    Ok(())
}
