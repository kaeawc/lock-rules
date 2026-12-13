//! Shows what a change did to Cargo.lock, and fails on the parts that need a person.

mod diff;
mod stale;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, ensure};
use clap::{Parser, Subcommand};

use diff::{Kind, Lock, compare};
use stale::stale;

#[derive(Parser)]
#[command(
    name = "lock-rules",
    version,
    args_conflicts_with_subcommands = true,
    about,
    after_help = "Fails when a package's checksum changes without its version, when a crate gains another \
                  version, and when a package comes from a source the old lockfile didn't use.\n\n\
                  Exit codes: 0 nothing needs a person, 1 something does, 2 can't compare."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Sub>,
    /// The commit to compare with: where it and the new side last had the same history, so what it gained since doesn't count.
    #[arg(long, default_value = "HEAD")]
    base: String,
    /// The commit to check; the file on disk (compared as HEAD) if not given.
    #[arg(long)]
    head: Option<String>,
    /// The lockfile, relative to the current directory.
    #[arg(long, default_value = "Cargo.lock")]
    lock: PathBuf,
    /// Accept another version of this crate (repeatable).
    #[arg(long, value_name = "CRATE")]
    allow_duplicate: Vec<String>,
    /// Report this kind of finding as a warning, which doesn't fail (repeatable).
    #[arg(long, value_name = "KIND")]
    warn: Vec<Kind>,
}

#[derive(Subcommand)]
enum Sub {
    /// Where a second workspace's lockfile is out of step with the first.
    Stale {
        /// The second workspace's lockfile, which should follow the first.
        #[arg(long)]
        lock: PathBuf,
        /// The first workspace's lockfile.
        #[arg(long)]
        with: PathBuf,
    },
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
    match &cli.command {
        Some(Sub::Stale { lock, with }) => check_stale(lock, with),
        None => check_change(cli),
    }
}

fn check_stale(lock: &Path, with: &Path) -> anyhow::Result<ExitCode> {
    let read = |path: &Path| -> anyhow::Result<Lock> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        Lock::parse(&text).with_context(|| format!("{}", path.display()))
    };
    let (here, there) = (read(lock)?, read(with)?);
    ensure!(lock.canonicalize()? != with.canonicalize()?, "--lock and --with are the same file, {}", lock.display());
    let (shared, problems) =
        stale(&here, &there, &with.display().to_string()).with_context(|| format!("{} and {}", lock.display(), with.display()))?;
    for line in &problems {
        println!("{line}");
    }
    eprintln!("lock-rules: {shared} shared crate(s), {} problem(s)", problems.len());
    Ok(if problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn check_change(cli: &Cli) -> anyhow::Result<ExitCode> {
    let start = merge_base(&cli.base, cli.head.as_deref().unwrap_or("HEAD"))?;
    let old = at_commit(&start, &cli.lock).with_context(|| format!("--base {}", cli.base))?;
    let new = match &cli.head {
        Some(head) => at_commit(head, &cli.lock)?,
        None => std::fs::read_to_string(&cli.lock).with_context(|| format!("read {}", cli.lock.display()))?,
    };
    let old = Lock::parse(&old).with_context(|| format!("{} at {}", cli.lock.display(), cli.base))?;
    let new = Lock::parse(&new).with_context(|| format!("{}", cli.lock.display()))?;
    let report = compare(&old, &new, &cli.allow_duplicate, &cli.warn).with_context(|| format!("{}", cli.lock.display()))?;
    for line in report.changes.iter().chain(&report.warnings).chain(&report.problems) {
        println!("{line}");
    }
    let warnings = if report.warnings.is_empty() { String::new() } else { format!(", {} warning(s)", report.warnings.len()) };
    eprintln!("lock-rules: {} change(s), {} problem(s){warnings}", report.changes.len(), report.problems.len());
    Ok(if report.problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn merge_base(base: &str, new: &str) -> anyhow::Result<String> {
    let out = Command::new("git").args(["merge-base", "--end-of-options", base, new]).output().context("start git")?;
    let said = String::from_utf8_lossy(&out.stderr);
    // Exit 1 with nothing said is how git tells that there is none.
    let none = out.status.code() == Some(1) && out.stdout.is_empty() && said.trim().is_empty();
    ensure!(!none, "no merge base of {base} and {new}; a shallow clone can cause this");
    ensure!(out.status.success(), "git merge-base {base} {new}: {}", said.trim());
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn at_commit(commit: &str, lock: &Path) -> anyhow::Result<String> {
    // `./` makes git read the path from the current directory, not from the repository's root.
    let object = format!("{commit}:./{}", lock.display());
    let out = Command::new("git").args(["show", "--end-of-options", &object]).output().context("start git")?;
    ensure!(out.status.success(), "git show {object}: {}", String::from_utf8_lossy(&out.stderr).trim());
    String::from_utf8(out.stdout).with_context(|| format!("{object} isn't UTF-8"))
}
