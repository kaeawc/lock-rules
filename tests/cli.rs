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
    git(&root, &["commit", "-qam", "two"]);
    assert_eq!(run(&["--base", "HEAD^", "--head", "HEAD"]), (Some(1), found.into()));

    assert_eq!(run(&["--base", "no-such-commit"]).0, Some(2));
    assert_eq!(run(&["--lock", "missing.lock"]).0, Some(2));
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
