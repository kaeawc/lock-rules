//! Shows what a change did to Cargo.lock, and fails on the parts that need a person.

mod diff;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, ensure};
use clap::Parser;

use diff::{Lock, compare};

#[derive(Parser)]
#[command(
    name = "lock-rules",
    version,
    about,
    after_help = "Fails when a package's checksum changes without its version, when a crate gains another \
                  version, and when a package comes from a source the old lockfile didn't use.\n\n\
                  Exit codes: 0 nothing needs a person, 1 something does, 2 can't compare."
)]
struct Cli {
    /// The commit to compare with.
    #[arg(long, default_value = "HEAD")]
    base: String,
    /// The commit to check; the file on disk if not given.
    #[arg(long)]
    head: Option<String>,
    /// The lockfile, relative to the current directory.
    #[arg(long, default_value = "Cargo.lock")]
    lock: PathBuf,
    /// Accept another version of this crate (repeatable).
    #[arg(long, value_name = "CRATE")]
    allow_duplicate: Vec<String>,
}

fn main() -> ExitCode {
    match run(&Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("lock-rules: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: &Cli) -> anyhow::Result<ExitCode> {
    let old = at_commit(&cli.base, &cli.lock)?;
    let new = match &cli.head {
        Some(head) => at_commit(head, &cli.lock)?,
        None => std::fs::read_to_string(&cli.lock).with_context(|| format!("read {}", cli.lock.display()))?,
    };
    let old = Lock::parse(&old).with_context(|| format!("{} at {}", cli.lock.display(), cli.base))?;
    let new = Lock::parse(&new).with_context(|| format!("{}", cli.lock.display()))?;
    let report = compare(&old, &new, &cli.allow_duplicate).with_context(|| format!("{}", cli.lock.display()))?;
    for line in report.changes.iter().chain(&report.problems) {
        println!("{line}");
    }
    eprintln!("lock-rules: {} change(s), {} problem(s)", report.changes.len(), report.problems.len());
    Ok(if report.problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn at_commit(commit: &str, lock: &Path) -> anyhow::Result<String> {
    // `./` makes git read the path from the current directory, not from the repository's root.
    let object = format!("{commit}:./{}", lock.display());
    let out = Command::new("git").args(["show", "--end-of-options", &object]).output().context("start git")?;
    ensure!(out.status.success(), "git show {object}: {}", String::from_utf8_lossy(&out.stderr).trim());
    String::from_utf8(out.stdout).with_context(|| format!("{object} isn't UTF-8"))
}
