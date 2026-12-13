//! Shows what a change did to Cargo.lock, and fails on the parts that need a person.

mod diff;
mod stale;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output};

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
    /// The commit to compare with, at its merge base with the new side: what it gained since doesn't count.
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
    /// Report this kind of finding as a warning, which doesn't fail (repeatable).
    #[arg(long, value_name = "KIND")]
    warn: Vec<Kind>,
    /// Print findings, and the reason for exit 2, as GitHub workflow commands, which show on the pull request.
    #[arg(long)]
    github: bool,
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
        /// Print findings, and the reason for exit 2, as GitHub workflow commands.
        #[arg(long)]
        github: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(code) => code,
        Err(e) => {
            let reason = harmless(&format!("{e:#}"));
            if cli.github || matches!(cli.command, Some(Sub::Stale { github: true, .. })) {
                eprintln!("::error title=lock-rules::{}", escape(&reason, false));
            } else {
                eprintln!("lock-rules: {reason}");
            }
            ExitCode::from(2)
        }
    }
}

fn run(cli: &Cli) -> anyhow::Result<ExitCode> {
    match &cli.command {
        Some(Sub::Stale { lock, with, github }) => check_stale(lock, with, *github),
        None => check_change(cli),
    }
}

fn check_stale(lock: &Path, with: &Path, github: bool) -> anyhow::Result<ExitCode> {
    let read = |path: &Path| -> anyhow::Result<Lock> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        Lock::parse(&text).with_context(|| format!("{}", path.display()))
    };
    let (here, there) = (read(lock)?, read(with)?);
    ensure!(lock.canonicalize()? != with.canonicalize()?, "--lock and --with are the same file, {}", lock.display());
    let (shared, problems) =
        stale(&here, &there, &with.display().to_string()).with_context(|| format!("{} and {}", lock.display(), with.display()))?;
    for line in &problems {
        println!("{}", if github { command(line, lock) } else { line.clone() });
    }
    eprintln!("lock-rules: {shared} shared crate(s), {} problem(s)", problems.len());
    Ok(if problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn check_change(cli: &Cli) -> anyhow::Result<ExitCode> {
    let start = merge_base(&cli.base, cli.head.as_deref())?;
    let split = || format!("{} at {start}, the merge base with {}", cli.lock.display(), cli.base);
    let old = at_commit(&start, &cli.lock).with_context(split)?;
    let new = match &cli.head {
        Some(head) => at_commit(head, &cli.lock)?,
        None => std::fs::read_to_string(&cli.lock).with_context(|| format!("read {}", cli.lock.display()))?,
    };
    let old = Lock::parse(&old).with_context(split)?;
    let new = Lock::parse(&new).with_context(|| format!("{}", cli.lock.display()))?;
    let report = compare(&old, &new, &cli.allow_duplicate, &cli.warn).with_context(|| format!("{}", cli.lock.display()))?;
    for line in &report.changes {
        println!("{line}");
    }
    for line in report.warnings.iter().chain(&report.problems) {
        println!("{}", if cli.github { command(line, &cli.lock) } else { line.clone() });
    }
    let warnings = if report.warnings.is_empty() { String::new() } else { format!(", {} warning(s)", report.warnings.len()) };
    eprintln!("lock-rules: {} change(s), {} problem(s){warnings}", report.changes.len(), report.problems.len());
    Ok(if report.problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

/// A finding, which starts with `? ` or `! `, as a workflow command: a warning or an error on `lock`.
fn command(line: &str, lock: &Path) -> String {
    let (level, text) = match line.strip_prefix("? ") {
        Some(text) => ("warning", text),
        None => ("error", line.strip_prefix("! ").unwrap_or(line)),
    };
    format!("::{level} file={},title=lock-rules::{}", escape(&lock.display().to_string(), true), escape(text, false))
}

/// An error can quote a broken lockfile: without what a terminal or GitHub would obey, which is `##[command]` anywhere.
fn harmless(reason: &str) -> String {
    let plain = |c: char| if c.is_control() && c != '\n' { c.escape_default().to_string() } else { c.to_string() };
    reason.chars().map(plain).collect::<String>().replace("##[", "## [")
}

/// GitHub's escapes, the percent first; a property also holds no `:` or `,`.
fn escape(text: &str, property: bool) -> String {
    let text = text.replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A");
    if property { text.replace(':', "%3A").replace(',', "%2C") } else { text }
}

/// The commit where `base` and the new side split. Without `head`, the new side is the file on disk, which during a merge
/// also has what is being merged.
fn merge_base(base: &str, head: Option<&str>) -> anyhow::Result<String> {
    let repo = git(&["rev-parse", "--is-shallow-repository", "--git-path", "MERGE_HEAD"])?;
    let repo = said(&repo)?;
    let (shallow, merging) = repo.split_once('\n').context("git rev-parse printed one line")?;
    let new = head.unwrap_or("HEAD");
    let merging = if head.is_none() && Path::new(merging).exists() { std::fs::read_to_string(merging)? } else { String::new() };
    let sides: Vec<&str> = [base, new].into_iter().chain(merging.lines()).collect();
    let out = git(&[&["merge-base", "--all", "--end-of-options"], &sides[..]].concat())?;
    ensure!(out.status.code() != Some(1), "{base} and {new} have no merge base; a shallow clone can cause this");
    let found = said(&out)?;
    ensure!(found.lines().count() == 1, "{base} and {new} have several merge bases; give --base the commit to compare with");
    // Missing history can make git answer an older commit, but not when one side is an ancestor of the other.
    if shallow == "true" {
        let whole = if merging.is_empty() { &sides[..] } else { &[base] };
        let tips = git(&[&["rev-list", "--no-walk", "--end-of-options"], whole, &["--"]].concat())?;
        let sure = said(&tips)?.lines().any(|tip| tip == found);
        ensure!(sure, "a shallow clone can't tell where {base} and {new} split; fetch the full history");
    }
    Ok(found)
}

fn at_commit(commit: &str, lock: &Path) -> anyhow::Result<String> {
    // `./` makes git read the path from the current directory, not from the repository's root.
    let object = format!("{commit}:./{}", lock.display());
    let out = git(&["show", "--end-of-options", &object])?;
    ensure!(out.status.success(), "git show {object}: {}", String::from_utf8_lossy(&out.stderr).trim());
    String::from_utf8(out.stdout).with_context(|| format!("{object} isn't UTF-8"))
}

fn git(args: &[&str]) -> anyhow::Result<Output> {
    Command::new("git").args(args).output().context("start git")
}

/// What git printed, or its error.
fn said(out: &Output) -> anyhow::Result<String> {
    ensure!(out.status.success(), "git: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_warning_and_an_error_become_commands() {
        let lock = Path::new("Cargo.lock");
        assert_eq!(
            command("? a: now compiled in 2 versions", lock),
            "::warning file=Cargo.lock,title=lock-rules::a: now compiled in 2 versions"
        );
        assert_eq!(command("! a 1.0.0: bad", lock), "::error file=Cargo.lock,title=lock-rules::a 1.0.0: bad");
    }

    #[test]
    fn an_error_holds_nothing_to_obey() {
        assert_eq!(harmless("a\n1 | \u{1b}[0m\r::error::x ###[error]é"), "a\n1 | \\u{1b}[0m\\r::error::x ### [error]é");
    }

    #[test]
    fn escapes_the_text_and_the_file() {
        let line = command("! 100% a\r\nb: c,d", Path::new("x:y,z%\n/Cargo.lock"));
        assert_eq!(line, "::error file=x%3Ay%2Cz%25%0A/Cargo.lock,title=lock-rules::100%25 a%0D%0Ab: c,d");
        assert_eq!(command("! %0A", Path::new("l")), "::error file=l,title=lock-rules::%250A", "a percent isn't escaped twice");
    }
}
