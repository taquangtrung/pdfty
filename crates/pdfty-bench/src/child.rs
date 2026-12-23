//! Child processes under a resident memory cap and a time limit.
//!
//! Every crate and every reference run through here, so a hostile file
//! that makes any of them blow up costs at most the cap, never the machine.

use std::fs;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

// ========================================================================
// Constants
// ========================================================================

const POLL_INTERVAL: Duration = Duration::from_millis(5);
const KB_PER_MB: u64 = 1024;

// ========================================================================
// Data Structures
// ========================================================================

/// The limits of one child process.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Caps {
    pub(crate) memory_mb: u64,
    pub(crate) timeout: Duration,
}

/// How a child process ended, and what it printed.
#[derive(Debug)]
pub(crate) struct Finished {
    pub(crate) end: ChildEnd,
    pub(crate) stderr: String,
    pub(crate) stdout: String,
}

/// How a child process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildEnd {
    /// It exited by itself, successfully or not.
    Exited(bool),
    /// It passed the memory cap and was killed.
    OverMemory,
    /// It passed the time limit and was killed.
    TimedOut,
}

// ========================================================================
// Running
// ========================================================================

/// Runs `command` under `caps`. The cap is on resident memory, polled while
/// the child runs: an address-space limit would also count stacks and
/// arenas a program reserves but never touches, and makes thread pools fail
/// to start. Both pipes are read on their own threads, so a child that
/// prints more than a pipe holds cannot stall.
pub(crate) fn run_capped(command: &mut Command, caps: Caps) -> Result<Finished> {
    let mut child =
        command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("cannot start a child process")?;
    let mut out = child.stdout.take().context("no child stdout")?;
    let mut err = child.stderr.take().context("no child stderr")?;
    let reader = thread::spawn(move || read_all(&mut out));
    let errors = thread::spawn(move || read_all(&mut err));
    let deadline = Instant::now() + caps.timeout;
    let end = loop {
        if let Some(status) = child.try_wait()? {
            break ChildEnd::Exited(status.success());
        }
        let over_time = Instant::now() >= deadline;
        let over_memory = resident_kb(child.id()) > caps.memory_mb * KB_PER_MB;
        if over_time || over_memory {
            child.kill()?;
            child.wait()?;
            break if over_memory { ChildEnd::OverMemory } else { ChildEnd::TimedOut };
        }
        thread::sleep(POLL_INTERVAL);
    };
    let stdout = reader.join().unwrap_or_default();
    let stderr = errors.join().unwrap_or_default();
    Ok(Finished { end, stderr, stdout })
}

fn read_all(pipe: &mut impl Read) -> String {
    let mut out = Vec::new();
    let _ = pipe.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

/// The resident memory of process `pid`, from `/proc`; 0 where it is unknown.
fn resident_kb(pid: u32) -> u64 {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap_or(0)
}
