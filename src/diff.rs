//! Reads lockfiles and compares them.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::ensure;
use serde::Deserialize;

#[derive(Deserialize)]
struct File {
    version: u32,
    #[serde(default)]
    package: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    /// Absent for the workspace's own crates.
    source: Option<String>,
    checksum: Option<String>,
}

/// Every version of a crate, each with where it comes from and its checksum.
type Versions = BTreeMap<(String, Option<String>), Option<String>>;

pub(crate) struct Lock(BTreeMap<String, Versions>);

impl Lock {
    pub(crate) fn parse(text: &str) -> anyhow::Result<Self> {
        let file: File = toml::from_str(text)?;
        // Versions 1 and 2 keep checksums elsewhere, so a changed one would go unseen.
        ensure!(matches!(file.version, 3 | 4), "lockfile version {} isn't supported (3 and 4 are)", file.version);
        let mut crates: BTreeMap<String, Versions> = BTreeMap::new();
        for p in file.package {
            crates.entry(p.name).or_default().insert((p.version, p.source), p.checksum);
        }
        Ok(Self(crates))
    }

    fn sources(&self) -> BTreeSet<&str> {
        self.0.values().flat_map(BTreeMap::keys).filter_map(|(_, source)| source.as_deref()).map(origin).collect()
    }
}

/// A source without its commit: moving a git dependency's `rev` isn't a new source.
fn origin(source: &str) -> &str {
    source.split(['?', '#']).next().unwrap_or(source)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) changes: Vec<String>,
    pub(crate) problems: Vec<String>,
}

pub(crate) fn compare(old: &Lock, new: &Lock, allow_duplicate: &[String]) -> Report {
    let mut report = Report::default();
    let none = Versions::new();
    let known = old.sources();
    let names: BTreeSet<&String> = old.0.keys().chain(new.0.keys()).collect();
    for name in names {
        let (was, is) = (old.0.get(name).unwrap_or(&none), new.0.get(name).unwrap_or(&none));
        let gone: Vec<&str> = was.keys().filter(|k| !is.contains_key(*k)).map(|(v, _)| v.as_str()).collect();
        let came: Vec<&str> = is.keys().filter(|k| !was.contains_key(*k)).map(|(v, _)| v.as_str()).collect();
        match (gone.as_slice(), came.as_slice()) {
            ([], []) => {}
            ([], came) => report.changes.push(format!("+ {name} {}", came.join(", "))),
            (gone, []) => report.changes.push(format!("- {name} {}", gone.join(", "))),
            (gone, came) => report.changes.push(format!("~ {name} {} -> {}", gone.join(", "), came.join(", "))),
        }
        for ((version, source), checksum) in is {
            if let Some(before) = was.get(&(version.clone(), source.clone()))
                && before != checksum
            {
                report.problems.push(format!("! {name} {version}: the checksum changed but the version didn't"));
            }
            if let Some(source) = source.as_deref().map(origin)
                && !known.contains(source)
                && !known.is_empty()
            {
                report.problems.push(format!("! {name} {version}: comes from a new source, {source}"));
            }
        }
        if is.len() > 1 && is.len() > was.len() && !allow_duplicate.contains(name) {
            let versions: Vec<&str> = is.keys().map(|(v, _)| v.as_str()).collect();
            report.problems.push(format!("! {name}: now compiled in {} versions, {}", is.len(), versions.join(" and ")));
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";

    fn lock(packages: &[(&str, &str, &str, &str)]) -> Lock {
        let mut text = "version = 4\n".to_owned();
        for (name, version, source, checksum) in packages {
            text += &format!("[[package]]\nname = '{name}'\nversion = '{version}'\n");
            if !source.is_empty() {
                text += &format!("source = '{source}'\nchecksum = '{checksum}'\n");
            }
        }
        Lock::parse(&text).unwrap()
    }

    fn problems(old: &Lock, new: &Lock) -> Vec<String> {
        compare(old, new, &[]).problems
    }

    #[test]
    fn ordinary_changes_are_listed_and_pass() {
        let old = lock(&[("app", "0.1.0", "", ""), ("a", "1.0.0", REGISTRY, "x"), ("b", "1.0.0", REGISTRY, "y")]);
        let new = lock(&[("app", "0.2.0", "", ""), ("a", "1.0.1", REGISTRY, "z"), ("c", "1.0.0", REGISTRY, "w")]);
        let report = compare(&old, &new, &[]);
        assert_eq!(report.changes, ["~ a 1.0.0 -> 1.0.1", "~ app 0.1.0 -> 0.2.0", "- b 1.0.0", "+ c 1.0.0"]);
        assert_eq!(report.problems, [""; 0]);
        assert_eq!(compare(&old, &old, &[]), Report::default());
    }

    #[test]
    fn a_checksum_that_changes_alone_is_a_problem() {
        let (old, new) = (lock(&[("a", "1.0.0", REGISTRY, "x")]), lock(&[("a", "1.0.0", REGISTRY, "y")]));
        assert_eq!(problems(&old, &new), ["! a 1.0.0: the checksum changed but the version didn't"]);
    }

    #[test]
    fn only_a_new_duplicate_is_a_problem() {
        let one = lock(&[("a", "1.0.0", REGISTRY, "x")]);
        let two = lock(&[("a", "1.0.0", REGISTRY, "x"), ("a", "2.0.0", REGISTRY, "y")]);
        assert_eq!(problems(&one, &two), ["! a: now compiled in 2 versions, 1.0.0 and 2.0.0"]);
        assert_eq!(problems(&two, &two), [""; 0]);
        assert_eq!(problems(&two, &one), [""; 0]);
        assert_eq!(compare(&one, &two, &["a".into()]).problems, [""; 0]);
    }

    #[test]
    fn a_new_source_is_a_problem_and_a_new_rev_is_not() {
        let at = |source: &str| lock(&[("a", "1.0.0", REGISTRY, "x"), ("b", "1.0.0", source, "y")]);
        let (one, two) = (at("git+https://github.com/o/b?rev=1#1"), at("git+https://github.com/o/b?rev=2#2"));
        assert_eq!(problems(&one, &two), [""; 0]);
        let moved = at("git+https://github.com/fork/b?rev=1#1");
        assert_eq!(problems(&one, &moved), ["! b 1.0.0: comes from a new source, git+https://github.com/fork/b"]);
    }

    #[test]
    fn a_lockfile_it_cannot_judge_is_refused() {
        for text in ["", "version = 2\n", "version = 5\n", "not toml"] {
            assert!(Lock::parse(text).is_err(), "{text:?}");
        }
    }
}
