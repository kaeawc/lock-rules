//! Shows what a change did to Cargo.lock, and fails on the parts that need a person.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Output, Stdio};

use anyhow::{Context, bail, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use lock_rules::{Kind, Lock, compare, stale};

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
    warn: Vec<Warn>,
    /// Print findings, and the reason for exit 2, as GitHub workflow commands, which show on the pull request.
    #[arg(long)]
    github: bool,
}

/// A finding that can be reported without failing.
#[derive(Clone, Copy, ValueEnum)]
enum Warn {
    /// A crate that is now compiled in more versions.
    Duplicate,
    /// A package from a source the old lockfile didn't use.
    Source,
}

impl From<Warn> for Kind {
    fn from(warn: Warn) -> Self {
        match warn {
            Warn::Duplicate => Self::Duplicate,
            Warn::Source => Self::Source,
        }
    }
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
    let found = stale(&here, &there, &with.display().to_string()).with_context(|| format!("{} and {}", lock.display(), with.display()))?;
    for problem in &found.problems {
        println!("{}", finding(Level::Problem, problem, github.then_some(lock)));
    }
    eprintln!("lock-rules: {} shared crate(s), {} problem(s)", found.shared, found.problems.len());
    Ok(if found.problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn check_change(cli: &Cli) -> anyhow::Result<ExitCode> {
    // Started first, so that it's ready when the merge base is known: most of git's time here is starting.
    let mut files = Command::new("git");
    files.args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let files = files.spawn().context("start git")?;
    let (start, head) = merge_base(&cli.base, cli.head.as_deref())?;
    let split = || format!("{} at {start}, the merge base with {}", cli.lock.display(), cli.base);
    let sides = if cli.head.is_some() { vec![&start, &head] } else { vec![&start] };
    let files = said_about(files, &sides, &cli.lock)?;
    let mut files = &files[..];
    let old = next_file(&mut files, &start, &cli.lock).with_context(split)?;
    let new = match &cli.head {
        Some(_) => next_file(&mut files, &head, &cli.lock)?,
        None => std::fs::read_to_string(&cli.lock).with_context(|| format!("read {}", cli.lock.display()))?,
    };
    let old = Lock::parse(&old).with_context(split)?;
    let new = Lock::parse(&new).with_context(|| format!("{}", cli.lock.display()))?;
    let warn: Vec<Kind> = cli.warn.iter().map(|&kind| kind.into()).collect();
    let report = compare(&old, &new, &cli.allow_duplicate, &warn).with_context(|| format!("{}", cli.lock.display()))?;
    for line in &report.changes {
        println!("{line}");
    }
    let github = cli.github.then_some(cli.lock.as_path());
    for (level, found) in [(Level::Warning, &report.warnings), (Level::Problem, &report.problems)] {
        for text in found {
            println!("{}", finding(level, text, github));
        }
    }
    let warnings = if report.warnings.is_empty() { String::new() } else { format!(", {} warning(s)", report.warnings.len()) };
    eprintln!("lock-rules: {} change(s), {} problem(s){warnings}", report.changes.len(), report.problems.len());
    Ok(if report.problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

#[derive(Clone, Copy)]
enum Level {
    Warning,
    Problem,
}

/// A finding as a line to print, or, with a lockfile to put it on, as a GitHub workflow command.
fn finding(level: Level, text: &str, github: Option<&Path>) -> String {
    let (mark, name) = match level {
        Level::Warning => ('?', "warning"),
        Level::Problem => ('!', "error"),
    };
    match github {
        Some(lock) => format!("::{name} file={},title=lock-rules::{}", escape(&lock.display().to_string(), true), escape(text, false)),
        None => format!("{mark} {text}"),
    }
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

/// The commit where `base` and the new side split, and the new side's commit. Without `head`, the new side is the file on
/// disk, which during a merge also has what is being merged.
fn merge_base(base: &str, head: Option<&str>) -> anyhow::Result<(String, String)> {
    let new = head.unwrap_or("HEAD");
    // git reads a missing side as HEAD, a leading dash as an option, and splits the range at its first `..`.
    let plain = !base.is_empty() && !new.is_empty() && !base.starts_with('-') && !base.contains("..");
    ensure!(plain, "{base:?} and {new:?} don't name two commits");
    let range = format!("{base}...{new}");
    let out = said(&git(&["rev-parse", "--is-shallow-repository", "--git-path", "MERGE_HEAD", &range, "--"])?)?;
    let lines: Vec<&str> = out.lines().collect();
    let odd = || format!("git rev-parse {range} printed {out:?}");
    let [shallow, merging, new_tip, base_tip, found @ .., "--"] = &lines[..] else { bail!(odd()) };
    // Two commits, then each merge base after a `^`. A side that isn't one commit can print something else.
    ensure!([new_tip, base_tip].iter().all(|tip| tip.bytes().all(|b| b.is_ascii_hexdigit())), odd());
    let found: Option<Vec<String>> = found.iter().map(|line| line.strip_prefix('^').map(str::to_owned)).collect();
    let mut found = found.with_context(odd)?;
    let merging = if head.is_none() && Path::new(merging).exists() { std::fs::read_to_string(merging)? } else { String::new() };
    if !merging.is_empty() {
        let sides: Vec<&str> = [*base_tip, *new_tip].into_iter().chain(merging.lines()).collect();
        let out = git(&[&["merge-base", "--all"], &sides[..]].concat())?;
        found = if out.status.code() == Some(1) { Vec::new() } else { said(&out)?.lines().map(str::to_owned).collect() };
    }
    ensure!(!found.is_empty(), "{base} and {new} have no merge base; a shallow clone can cause this");
    ensure!(found.len() == 1, "{base} and {new} have several merge bases; give --base the commit to compare with");
    let found = found.remove(0);
    // Missing history can make git answer an older commit, but not when one side is an ancestor of the other.
    if *shallow == "true" {
        // A tip can be a tag; this prints its commit.
        let whole = if merging.is_empty() { &[*base_tip, *new_tip][..] } else { &[*base_tip] };
        let tips = said(&git(&[&["rev-list", "--no-walk"], whole].concat())?)?;
        let sure = tips.lines().any(|tip| tip == found);
        ensure!(sure, "a shallow clone can't tell where {base} and {new} split; fetch the full history");
    }
    Ok((found, (*new_tip).to_owned()))
}

/// What `git cat-file --batch` says about the lockfile at each commit.
fn said_about(mut files: Child, commits: &[&String], lock: &Path) -> anyhow::Result<Vec<u8>> {
    // git takes one object per line, and drops a carriage return at its end. A path this long names no file, and could
    // fill the pipe while git waits for us to read.
    let path = lock.display().to_string();
    ensure!(!path.contains(['\n', '\r']) && path.len() < 8192, "{path:?} isn't a path git can be asked for");
    let objects: String = commits.iter().map(|commit| object(commit, lock) + "\n").collect();
    let mut stdin = files.stdin.take().context("git has no input")?;
    stdin.write_all(objects.as_bytes()).context("write to git")?;
    drop(stdin);
    let out = files.wait_with_output()?;
    ensure!(out.status.success(), "git cat-file: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(out.stdout)
}

/// Takes the next file off `files`: `<id> blob <size>`, the text and a line break, or `<object> missing`.
fn next_file(files: &mut &[u8], commit: &str, lock: &Path) -> anyhow::Result<String> {
    let object = object(commit, lock);
    let end = files.iter().position(|&b| b == b'\n').with_context(|| format!("git said nothing about {object}"))?;
    let line = String::from_utf8_lossy(&files[..end]);
    let size = line.split_once(" blob ").and_then(|(_, size)| size.parse::<usize>().ok());
    let size = size.with_context(|| format!("git has no file {object}"))?;
    let text = files.get(end + 1..end + 1 + size).with_context(|| format!("git stopped inside {object}"))?;
    *files = files.get(end + size + 2..).unwrap_or_default();
    String::from_utf8(text.to_vec()).with_context(|| format!("{object} isn't UTF-8"))
}

/// `./` makes git read the path from the current directory, not from the repository's root.
fn object(commit: &str, lock: &Path) -> String {
    format!("{commit}:./{}", lock.display())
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
    fn a_finding_is_a_marked_line_or_a_command() {
        let lock = Some(Path::new("Cargo.lock"));
        assert_eq!(finding(Level::Warning, "a: x", None), "? a: x");
        assert_eq!(finding(Level::Problem, "a: x", None), "! a: x");
        assert_eq!(finding(Level::Warning, "a: x", lock), "::warning file=Cargo.lock,title=lock-rules::a: x");
        assert_eq!(finding(Level::Problem, "a: x", lock), "::error file=Cargo.lock,title=lock-rules::a: x");
    }

    #[test]
    fn an_error_holds_nothing_to_obey() {
        assert_eq!(harmless("a\n1 | \u{1b}[0m\r::error::x ###[error]é"), "a\n1 | \\u{1b}[0m\\r::error::x ### [error]é");
    }

    #[test]
    fn escapes_the_text_and_the_file() {
        let line = finding(Level::Problem, "100% a\r\nb: c,d", Some(Path::new("x:y,z%\n/Cargo.lock")));
        assert_eq!(line, "::error file=x%3Ay%2Cz%25%0A/Cargo.lock,title=lock-rules::100%25 a%0D%0Ab: c,d");
        let line = finding(Level::Problem, "%0A", Some(Path::new("l")));
        assert_eq!(line, "::error file=l,title=lock-rules::%250A", "a percent isn't escaped twice");
    }
}
