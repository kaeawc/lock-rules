//! Runs the built binary on a throwaway git repository.

use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) {
    let id = ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"];
    assert!(Command::new("git").args(id).args(args).current_dir(root).status().expect("git").success(), "{args:?}");
}

#[test]
fn compares_a_commit_with_the_file_on_disk_or_another_commit() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("repo");
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("desktop");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_lock-rules")).args(args).current_dir(&dir).output().expect("run lock-rules");
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let package = |version: &str| format!("[[package]]\nname = \"a\"\nversion = \"{version}\"\n");
    let write = |text: String| std::fs::write(dir.join("Cargo.lock"), format!("version = 4\n{text}")).expect("write");

    git(&root, &["init", "-q"]);
    write(package("1.0.0"));
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "one"]);
    assert_eq!(run(&[]), (Some(0), String::new()));

    write(package("1.0.0") + &package("2.0.0"));
    let found = "+ a 2.0.0\n! a: now compiled in 2 versions, 1.0.0 and 2.0.0\n";
    assert_eq!(run(&[]), (Some(1), found.into()), "a lockfile below the repository's root");
    assert_eq!(run(&["--allow-duplicate", "a"]).0, Some(0));
    assert_eq!(run(&["--warn", "source"]), (Some(1), found.into()), "another kind doesn't help");
    git(&root, &["commit", "-qam", "two"]);
    assert_eq!(run(&["--base", "HEAD^", "--head", "HEAD"]), (Some(1), found.into()));

    assert_eq!(run(&["--base", "no-such-commit"]).0, Some(2));
    assert_eq!(run(&["--lock", "missing.lock"]).0, Some(2));
}

#[test]
fn warns_without_failing() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("warn");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let package = |version: &str| format!("[[package]]\nname = \"a\"\nversion = \"{version}\"\n");
    let write = |text: String| std::fs::write(root.join("Cargo.lock"), format!("version = 4\n{text}")).expect("write");
    git(&root, &["init", "-q"]);
    write(package("1.0.0"));
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "one"]);
    write(package("1.0.0") + &package("2.0.0"));
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_lock-rules")).args(args).current_dir(&root).output().expect("run lock-rules");
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (code, out, err) = run(&["--warn", "duplicate"]);
    assert_eq!(code, Some(0));
    assert_eq!(out, "+ a 2.0.0\n? a: now compiled in 2 versions, 1.0.0 and 2.0.0\n");
    assert_eq!(err, "lock-rules: 1 change(s), 0 problem(s), 1 warning(s)\n");
    assert_eq!(run(&[]).2, "lock-rules: 1 change(s), 1 problem(s)\n");
    let sourced = |version: &str, source: &str| package(version) + &format!("source = \"{source}\"\n");
    write(sourced("1.0.0", "git+https://github.com/o/a#1"));
    git(&root, &["commit", "-qam", "two"]);
    write(sourced("1.0.0", "git+https://github.com/o/a#1") + &sourced("2.0.0", "git+https://github.com/fork/a#1"));
    let (code, out, err) = run(&["--warn", "duplicate"]);
    assert_eq!(code, Some(1), "a warning doesn't hide a problem");
    let source = "! a 2.0.0: comes from a new source, git+https://github.com/fork/a\n";
    assert_eq!(out, format!("+ a 2.0.0\n? a: now compiled in 2 versions, 1.0.0 and 2.0.0\n{source}"));
    assert_eq!(err, "lock-rules: 1 change(s), 1 problem(s), 1 warning(s)\n");
    assert_eq!(run(&["--warn", "nonsense"]).0, Some(2), "an unknown kind is a usage error");
}

#[test]
fn says_which_dependency_brought_a_crate_in() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("via");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let package = |name: &str, dependencies: &str, source: bool| {
        let source = if source { format!("source = \"{registry}\"\n") } else { String::new() };
        format!("[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\ndependencies = [{dependencies}]\n{source}")
    };
    let write = |text: String| std::fs::write(root.join("Cargo.lock"), format!("version = 4\n{text}")).expect("write");

    git(&root, &["init", "-q"]);
    write(package("app", "", false));
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "one"]);
    write(package("app", "\"a\"", false) + &package("a", "\"b\"", true) + &package("b", "", true));
    let out = Command::new(env!("CARGO_BIN_EXE_lock-rules")).current_dir(&root).output().expect("run lock-rules");
    assert_eq!(
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned()),
        (Some(0), "+ a 1.0.0 (direct)\n+ b 1.0.0 (via a)\n".into())
    );
}

#[test]
fn says_where_a_second_lockfile_is_out_of_step() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stale");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let lock = |version: &str, dep: &str| {
        format!(
            "version = 4\n[[package]]\nname = \"core\"\nversion = \"0.1.0\"\ndependencies = [\"a\"]\n\
             [[package]]\nname = \"a\"\nversion = \"{version}\"\nsource = \"{registry}\"\nchecksum = \"x\"\n{dep}"
        )
    };
    std::fs::write(root.join("first.lock"), lock("0.23.1", "")).expect("write");
    std::fs::write(root.join("same.lock"), lock("0.23.2", "")).expect("write");
    std::fs::write(root.join("old.lock"), lock("0.22.1", "")).expect("write");
    std::fs::write(root.join("dangling.lock"), lock("0.23.1", "dependencies = [\"zz\"]\n")).expect("write");
    std::fs::write(root.join("other.lock"), "version = 4\n[[package]]\nname = \"x\"\nversion = \"1.0.0\"\n").expect("write");
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_lock-rules")).args(args).current_dir(&root).output().expect("run lock-rules");
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let stale = |lock: &str| run(&["stale", "--lock", lock, "--with", "first.lock"]);

    assert_eq!(stale("same.lock"), (Some(0), String::new(), "lock-rules: 1 shared crate(s), 0 problem(s)\n".into()));
    assert_eq!(
        stale("old.lock"),
        (Some(1), "! core: a 0.22.1 here, 0.23.1 in first.lock\n".into(), "lock-rules: 1 shared crate(s), 1 problem(s)\n".into())
    );
    assert_eq!(stale("other.lock").0, Some(2), "no shared crate");
    assert_eq!(stale("dangling.lock").0, Some(2), "an entry that matches nothing");
    assert_eq!(stale("missing.lock").0, Some(2), "no such file");
    assert_eq!(run(&["stale", "--lock", "same.lock"]).0, Some(2), "--with is required");
    assert_eq!(stale("./first.lock").0, Some(2), "a file against itself");
    let mixed = run(&["--base", "HEAD", "stale", "--lock", "same.lock", "--with", "first.lock"]);
    assert_eq!(mixed.0, Some(2), "compare flags don't mix with stale");
    let warn = run(&["--warn", "duplicate", "stale", "--lock", "same.lock", "--with", "first.lock"]);
    assert_eq!(warn.0, Some(2), "--warn doesn't mix with stale");
}
