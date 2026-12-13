//! Reads lockfiles and compares them.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, ensure};
use clap::ValueEnum;
use serde::Deserialize;

#[derive(Deserialize)]
struct File {
    version: u32,
    #[serde(default)]
    package: Vec<Package>,
}

#[derive(Deserialize)]
pub(crate) struct Package {
    pub(crate) name: String,
    pub(crate) version: String,
    /// Absent for the workspace's own crates.
    pub(crate) source: Option<String>,
    checksum: Option<String>,
    #[serde(default)]
    dependencies: Vec<String>,
}

/// Every version of a crate, each with where it comes from and its checksum.
type Versions = BTreeMap<(String, Option<String>), Option<String>>;

pub(crate) struct Lock {
    crates: BTreeMap<String, Versions>,
    pub(crate) packages: Vec<Package>,
}

impl Lock {
    pub(crate) fn parse(text: &str) -> anyhow::Result<Self> {
        let file: File = toml::from_str(text)?;
        // Versions 1 and 2 keep checksums elsewhere, so a changed one would go unseen.
        ensure!(matches!(file.version, 3 | 4), "lockfile version {} isn't supported (3 and 4 are)", file.version);
        let mut crates: BTreeMap<String, Versions> = BTreeMap::new();
        for p in &file.package {
            crates.entry(p.name.clone()).or_default().insert((p.version.clone(), p.source.clone()), p.checksum.clone());
        }
        Ok(Self { crates, packages: file.package })
    }

    fn sources(&self) -> BTreeSet<&str> {
        self.crates.values().flat_map(BTreeMap::keys).filter_map(|(_, source)| source.as_deref()).map(origin).collect()
    }

    /// For each package, the packages it depends on.
    pub(crate) fn dependencies(&self) -> anyhow::Result<Vec<Vec<usize>>> {
        let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, p) in self.packages.iter().enumerate() {
            by_name.entry(&p.name).or_default().push(i);
        }
        let mut found = vec![Vec::new(); self.packages.len()];
        for (i, p) in self.packages.iter().enumerate() {
            for entry in &p.dependencies {
                // `name`, `name version` or `name version (source)`, the source without its commit.
                let mut parts = entry.splitn(3, ' ');
                let (name, version) = (parts.next().unwrap_or_default(), parts.next());
                // A third part that isn't wrapped in parentheses is no source at all: it matches nothing.
                let source = parts.next().map(|s| s.strip_prefix('(').and_then(|s| s.strip_suffix(')')));
                let mut hits: Vec<usize> = by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&j| {
                        let q = &self.packages[j];
                        version.is_none_or(|v| q.version == v)
                            && source.is_none_or(|s| s.is_some_and(|s| q.source.as_deref().map(no_commit) == Some(s)))
                    })
                    .collect();
                // Our own crate and a published one can share a name and version; Cargo leaves ours without a source.
                if hits.len() > 1 && version.is_some() && source.is_none() {
                    hits.retain(|&j| self.packages[j].source.is_none());
                }
                let [j] = hits.as_slice() else {
                    bail!("{entry:?}, a dependency of {} {}, matches {} packages", p.name, p.version, hits.len());
                };
                found[i].push(*j);
            }
        }
        Ok(found)
    }

    /// For each package, the packages that depend on it.
    fn dependents(&self) -> anyhow::Result<Vec<Vec<usize>>> {
        let mut found = vec![Vec::new(); self.packages.len()];
        for (i, deps) in self.dependencies()?.into_iter().enumerate() {
            for j in deps {
                found[j].push(i);
            }
        }
        Ok(found)
    }

    /// How a package came in: `direct` if one of our own crates depends on it, else the direct dependencies above it.
    fn via(&self, found: &[Vec<usize>], package: usize) -> Option<String> {
        let own = |i: usize| self.packages[i].source.is_none();
        if own(package) {
            return None;
        }
        if found[package].iter().any(|&d| own(d)) {
            return Some("direct".into());
        }
        let (mut names, mut seen, mut todo) = (BTreeSet::new(), BTreeSet::from([package]), vec![package]);
        while let Some(i) = todo.pop() {
            for &d in &found[i] {
                if own(d) && !own(i) {
                    names.insert(self.packages[i].name.as_str());
                }
                // Past our own crates too: one can patch a crate that a published one depends on.
                if seen.insert(d) {
                    todo.push(d);
                }
            }
        }
        let names: Vec<&str> = names.into_iter().collect();
        match names.as_slice() {
            [] => None,
            [a, b, c, rest @ ..] if !rest.is_empty() => Some(format!("via {a}, {b}, {c} and {} more", rest.len())),
            names => Some(format!("via {}", names.join(", "))),
        }
    }
}

/// A source without its commit: an entry in `dependencies` has none.
fn no_commit(source: &str) -> &str {
    source.split('#').next().unwrap_or(source)
}

/// A source without its commit: moving a git dependency's `rev` isn't a new source.
fn origin(source: &str) -> &str {
    source.split(['?', '#']).next().unwrap_or(source)
}

/// A finding that can be reported without failing.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Kind {
    /// A crate that is now compiled in more versions.
    Duplicate,
    /// A package from a source the old lockfile didn't use.
    Source,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) changes: Vec<String>,
    pub(crate) warnings: Vec<String>,
    pub(crate) problems: Vec<String>,
}

impl Report {
    /// A warning if `kind` is one of `warn`, else a problem.
    fn flag(&mut self, warn: &[Kind], kind: Kind, line: String) {
        if warn.contains(&kind) {
            self.warnings.push(format!("? {line}"));
        } else {
            self.problems.push(format!("! {line}"));
        }
    }
}

pub(crate) fn compare(old: &Lock, new: &Lock, allow_duplicate: &[String], warn: &[Kind]) -> anyhow::Result<Report> {
    let found = new.dependents()?;
    let mut report = Report::default();
    let none = Versions::new();
    let known = old.sources();
    let names: BTreeSet<&String> = old.crates.keys().chain(new.crates.keys()).collect();
    for name in names {
        let (was, is) = (old.crates.get(name).unwrap_or(&none), new.crates.get(name).unwrap_or(&none));
        let gone: Vec<&str> = was.keys().filter(|k| !is.contains_key(*k)).map(|(v, _)| v.as_str()).collect();
        let came: Vec<&(String, Option<String>)> = is.keys().filter(|k| !was.contains_key(*k)).collect();
        let came_versions: Vec<&str> = came.iter().map(|(v, _)| v.as_str()).collect();
        match (gone.as_slice(), came.as_slice()) {
            ([], []) => {}
            ([], came) => {
                let versions: Vec<String> = came
                    .iter()
                    .map(|(version, source)| {
                        let at = new.packages.iter().position(|p| p.name == *name && p.version == *version && p.source == *source);
                        match at.and_then(|i| new.via(&found, i)) {
                            Some(how) => format!("{version} ({how})"),
                            None => version.clone(),
                        }
                    })
                    .collect();
                report.changes.push(format!("+ {name} {}", versions.join(", ")));
            }
            (gone, []) => report.changes.push(format!("- {name} {}", gone.join(", "))),
            (gone, _) => report.changes.push(format!("~ {name} {} -> {}", gone.join(", "), came_versions.join(", "))),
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
                report.flag(warn, Kind::Source, format!("{name} {version}: comes from a new source, {source}"));
            }
        }
        if is.len() > 1 && is.len() > was.len() && !allow_duplicate.contains(name) {
            let versions: Vec<&str> = is.keys().map(|(v, _)| v.as_str()).collect();
            report.flag(warn, Kind::Duplicate, format!("{name}: now compiled in {} versions, {}", is.len(), versions.join(" and ")));
        }
    }
    Ok(report)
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
        compare(old, new, &[], &[]).unwrap().problems
    }

    #[test]
    fn ordinary_changes_are_listed_and_pass() {
        let old = lock(&[("app", "0.1.0", "", ""), ("a", "1.0.0", REGISTRY, "x"), ("b", "1.0.0", REGISTRY, "y")]);
        let new = lock(&[("app", "0.2.0", "", ""), ("a", "1.0.1", REGISTRY, "z"), ("c", "1.0.0", REGISTRY, "w")]);
        let report = compare(&old, &new, &[], &[]).unwrap();
        assert_eq!(report.changes, ["~ a 1.0.0 -> 1.0.1", "~ app 0.1.0 -> 0.2.0", "- b 1.0.0", "+ c 1.0.0"]);
        assert_eq!(report.problems, [""; 0]);
        assert_eq!(compare(&old, &old, &[], &[]).unwrap(), Report::default());
    }

    #[test]
    fn a_checksum_that_changes_alone_is_a_problem() {
        let (old, new) = (lock(&[("a", "1.0.0", REGISTRY, "x")]), lock(&[("a", "1.0.0", REGISTRY, "y")]));
        assert_eq!(problems(&old, &new), ["! a 1.0.0: the checksum changed but the version didn't"]);
    }

    fn warned(old: &Lock, new: &Lock, warn: &[Kind]) -> Report {
        compare(old, new, &[], warn).unwrap()
    }

    #[test]
    fn a_warned_kind_moves_from_problems_to_warnings_and_the_other_stays() {
        let old = lock(&[("a", "1.0.0", REGISTRY, "x"), ("b", "1.0.0", "git+https://github.com/o/b#1", "y")]);
        let new =
            lock(&[("a", "1.0.0", REGISTRY, "x"), ("a", "2.0.0", REGISTRY, "z"), ("b", "1.0.0", "git+https://github.com/fork/b#1", "y")]);
        let dup = "a: now compiled in 2 versions, 1.0.0 and 2.0.0";
        let src = "b 1.0.0: comes from a new source, git+https://github.com/fork/b";
        let both = warned(&old, &new, &[]);
        assert_eq!(both.problems, [format!("! {dup}"), format!("! {src}")]);
        assert_eq!(both.warnings, [""; 0]);
        let d = warned(&old, &new, &[Kind::Duplicate]);
        assert_eq!((d.warnings, d.problems), ([format!("? {dup}")].into(), [format!("! {src}")].into()));
        let s = warned(&old, &new, &[Kind::Source]);
        assert_eq!((s.warnings, s.problems), ([format!("? {src}")].into(), [format!("! {dup}")].into()));
        let all = warned(&old, &new, &[Kind::Duplicate, Kind::Source]);
        assert_eq!((all.warnings, all.problems), ([format!("? {dup}"), format!("? {src}")].into(), vec![]));
    }

    #[test]
    fn a_checksum_change_stays_a_problem_with_every_kind_warned() {
        let (old, new) = (lock(&[("a", "1.0.0", REGISTRY, "x")]), lock(&[("a", "1.0.0", REGISTRY, "y")]));
        let report = warned(&old, &new, &[Kind::Duplicate, Kind::Source]);
        assert_eq!(report.problems, ["! a 1.0.0: the checksum changed but the version didn't"]);
        assert_eq!(report.warnings, [""; 0]);
    }

    #[test]
    fn allowing_a_duplicate_silences_it_even_when_warned() {
        let one = lock(&[("a", "1.0.0", REGISTRY, "x")]);
        let two = lock(&[("a", "1.0.0", REGISTRY, "x"), ("a", "2.0.0", REGISTRY, "y")]);
        let report = compare(&one, &two, &["a".into()], &[Kind::Duplicate]).unwrap();
        assert_eq!((report.warnings, report.problems), (vec![], vec![]));
    }

    #[test]
    fn only_a_new_duplicate_is_a_problem() {
        let one = lock(&[("a", "1.0.0", REGISTRY, "x")]);
        let two = lock(&[("a", "1.0.0", REGISTRY, "x"), ("a", "2.0.0", REGISTRY, "y")]);
        assert_eq!(problems(&one, &two), ["! a: now compiled in 2 versions, 1.0.0 and 2.0.0"]);
        assert_eq!(problems(&two, &two), [""; 0]);
        assert_eq!(problems(&two, &one), [""; 0]);
        assert_eq!(compare(&one, &two, &["a".into()], &[]).unwrap().problems, [""; 0]);
    }

    #[test]
    fn a_new_source_is_a_problem_and_a_new_rev_is_not() {
        let at = |source: &str| lock(&[("a", "1.0.0", REGISTRY, "x"), ("b", "1.0.0", source, "y")]);
        let (one, two) = (at("git+https://github.com/o/b?rev=1#1"), at("git+https://github.com/o/b?rev=2#2"));
        assert_eq!(problems(&one, &two), [""; 0]);
        let moved = at("git+https://github.com/fork/b?rev=1#1");
        assert_eq!(problems(&one, &moved), ["! b 1.0.0: comes from a new source, git+https://github.com/fork/b"]);
    }

    /// A package with its dependency entries; no source means one of our own crates.
    type Entry = (String, String, String, Vec<String>);

    fn p(name: &str, version: &str, source: &str, deps: &[&str]) -> Entry {
        (name.into(), version.into(), source.into(), deps.iter().map(|d| (*d).to_owned()).collect())
    }

    fn graph(packages: &[Entry]) -> Lock {
        let mut text = "version = 4\n".to_owned();
        for (name, version, source, deps) in packages {
            text += &format!("[[package]]\nname = '{name}'\nversion = '{version}'\ndependencies = {deps:?}\n");
            if !source.is_empty() {
                text += &format!("source = '{source}'\nchecksum = 'x'\n");
            }
        }
        Lock::parse(&text).unwrap()
    }

    /// The lines for a workspace of `app`, which had no dependencies, and now has `packages`.
    fn added(packages: &[Entry]) -> Vec<String> {
        compare(&graph(&[p("app", "0.1.0", "", &[])]), &graph(packages), &[], &[]).unwrap().changes
    }

    #[test]
    fn a_dependency_of_our_own_crate_is_direct() {
        let new = [p("app", "0.1.0", "", &["a"]), p("a", "1.0.0", REGISTRY, &[])];
        assert_eq!(added(&new), ["+ a 1.0.0 (direct)"]);
    }

    #[test]
    fn a_crate_is_via_the_direct_dependency_it_hangs_from() {
        let new = [
            p("app", "0.1.0", "", &["a"]),
            p("a", "1.0.0", REGISTRY, &["b"]),
            p("b", "1.0.0", REGISTRY, &["c"]),
            p("c", "1.0.0", REGISTRY, &[]),
        ];
        assert_eq!(added(&new), ["+ a 1.0.0 (direct)", "+ b 1.0.0 (via a)", "+ c 1.0.0 (via a)"]);
    }

    #[test]
    fn several_direct_dependencies_are_sorted_and_named_once() {
        let new = [
            p("app", "0.1.0", "", &["z", "a"]),
            p("z", "1.0.0", REGISTRY, &["c"]),
            p("a", "1.0.0", REGISTRY, &["b", "c"]),
            p("b", "1.0.0", REGISTRY, &["c"]),
            p("c", "1.0.0", REGISTRY, &[]),
        ];
        assert_eq!(added(&new)[2], "+ c 1.0.0 (via a, z)");
    }

    #[test]
    fn a_direct_dependency_above_another_or_above_our_own_crate_is_named() {
        let above = [
            p("app", "0.1.0", "", &["a", "z"]),
            p("z", "1.0.0", REGISTRY, &["a"]),
            p("a", "1.0.0", REGISTRY, &["c"]),
            p("c", "1.0.0", REGISTRY, &[]),
        ];
        assert_eq!(added(&above)[1], "+ c 1.0.0 (via a, z)");
        let patched = [
            p("app", "0.1.0", "", &["z"]),
            p("z", "1.0.0", REGISTRY, &["foo"]),
            p("foo", "1.0.0", "", &["b"]),
            p("b", "1.0.0", REGISTRY, &["c"]),
            p("c", "1.0.0", REGISTRY, &[]),
        ];
        assert_eq!(added(&patched)[1], "+ c 1.0.0 (via b, z)");
    }

    #[test]
    fn more_than_three_direct_dependencies_are_counted() {
        let names = ["a", "b", "c", "d", "e"];
        let via = |n: usize| {
            let mut new = vec![p("app", "0.1.0", "", &names[..n]), p("x", "1.0.0", REGISTRY, &[])];
            new.extend(names[..n].iter().map(|name| p(name, "1.0.0", REGISTRY, &["x"])));
            added(&new).pop().unwrap()
        };
        assert_eq!(via(3), "+ x 1.0.0 (via a, b, c)");
        assert_eq!(via(4), "+ x 1.0.0 (via a, b, c and 1 more)");
        assert_eq!(via(5), "+ x 1.0.0 (via a, b, c and 2 more)");
    }

    #[test]
    fn each_version_on_a_line_is_annotated_on_its_own() {
        let new = [
            p("app", "0.1.0", "", &["a", "x 2.0.0"]),
            p("a", "1.0.0", REGISTRY, &["x 1.0.0"]),
            p("x", "1.0.0", REGISTRY, &[]),
            p("x", "2.0.0", REGISTRY, &[]),
        ];
        assert_eq!(added(&new)[1], "+ x 1.0.0 (via a), 2.0.0 (direct)");
    }

    #[test]
    fn our_own_crates_and_crates_nothing_reaches_have_no_annotation() {
        let new = [
            p("app", "0.1.0", "", &["lib"]),
            p("lib", "0.1.0", "", &["a"]),
            p("a", "1.0.0", REGISTRY, &["b"]),
            p("b", "1.0.0", REGISTRY, &[]),
            p("orphan", "1.0.0", REGISTRY, &[]),
        ];
        assert_eq!(added(&new), ["+ a 1.0.0 (direct)", "+ b 1.0.0 (via a)", "+ lib 0.1.0", "+ orphan 1.0.0"]);
    }

    #[test]
    fn an_entry_is_a_name_a_version_or_a_version_and_a_source_without_its_commit() {
        let git = "git+https://github.com/o/g?rev=1";
        let new = [
            p("app", "0.1.0", "", &["a", "b 2.0.0", &format!("g 1.0.0 ({git})")]),
            p("a", "1.0.0", REGISTRY, &["b 1.0.0", &format!("g 1.0.0 ({REGISTRY})")]),
            p("b", "1.0.0", REGISTRY, &[]),
            p("b", "2.0.0", REGISTRY, &[]),
            p("g", "1.0.0", REGISTRY, &[]),
            p("g", "1.0.0", &format!("{git}#abc"), &[]),
        ];
        let lines = added(&new);
        assert_eq!(lines[1], "+ b 1.0.0 (via a), 2.0.0 (direct)");
        assert_eq!(lines[2], "+ g 1.0.0 (direct), 1.0.0 (via a)");
    }

    #[test]
    fn a_source_may_end_in_a_parenthesis() {
        let git = "git+https://github.com/o/g?branch=fix(x)";
        let new = [
            p("app", "0.1.0", "", &[&format!("g 1.0.0 ({git})")]),
            p("g", "1.0.0", REGISTRY, &[]),
            p("g", "1.0.0", &format!("{git}#abc"), &[]),
        ];
        assert_eq!(added(&new), ["+ g 1.0.0 (direct), 1.0.0"]);
    }

    #[test]
    fn an_entry_without_a_source_is_our_own_crate_when_a_published_one_has_the_same_version() {
        let new = [
            p("app", "0.1.0", "", &["foo 1.0.0"]),
            p("foo", "1.0.0", "", &[]),
            p("foo", "1.0.0", REGISTRY, &[]),
            p("a", "1.0.0", REGISTRY, &[&format!("foo 1.0.0 ({REGISTRY})")]),
        ];
        assert_eq!(added(&new), ["+ a 1.0.0", "+ foo 1.0.0, 1.0.0"], "neither is direct");
    }

    #[test]
    fn an_entry_that_matches_nothing_or_several_packages_is_refused() {
        let refused = |entry: &str| {
            let new = [p("app", "0.1.0", "", &[entry]), p("b", "1.0.0", REGISTRY, &[]), p("b", "2.0.0", REGISTRY, &[])];
            compare(&graph(&[]), &graph(&new), &[], &[]).unwrap_err().to_string()
        };
        assert_eq!(refused("zz"), "\"zz\", a dependency of app 0.1.0, matches 0 packages");
        assert_eq!(refused("b 3.0.0"), "\"b 3.0.0\", a dependency of app 0.1.0, matches 0 packages");
        assert_eq!(refused("b"), "\"b\", a dependency of app 0.1.0, matches 2 packages");
    }

    #[test]
    fn an_entry_whose_third_part_is_not_in_parentheses_matches_nothing() {
        let new = [p("app", "0.1.0", "", &["a 1.0.0 x"]), p("a", "1.0.0", REGISTRY, &[])];
        let err = compare(&graph(&[]), &graph(&new), &[], &[]).unwrap_err().to_string();
        assert_eq!(err, "\"a 1.0.0 x\", a dependency of app 0.1.0, matches 0 packages");
    }

    #[test]
    fn a_cycle_ends() {
        let new = [p("app", "0.1.0", "", &["a"]), p("a", "1.0.0", REGISTRY, &["b"]), p("b", "1.0.0", REGISTRY, &["a"])];
        assert_eq!(added(&new), ["+ a 1.0.0 (direct)", "+ b 1.0.0 (via a)"]);
    }

    #[test]
    fn other_lines_do_not_change() {
        let old = lock(&[("a", "1.0.0", REGISTRY, "x"), ("b", "1.0.0", REGISTRY, "x"), ("c", "1.0.0", REGISTRY, "x")]);
        let new = lock(&[("a", "1.0.1", REGISTRY, "x"), ("c", "1.0.0", REGISTRY, "y")]);
        let report = compare(&old, &new, &[], &[]).unwrap();
        assert_eq!(report.changes, ["~ a 1.0.0 -> 1.0.1", "- b 1.0.0"]);
        assert_eq!(report.problems, ["! c 1.0.0: the checksum changed but the version didn't"]);
    }

    #[test]
    fn a_lockfile_it_cannot_judge_is_refused() {
        for text in ["", "version = 2\n", "version = 5\n", "not toml"] {
            assert!(Lock::parse(text).is_err(), "{text:?}");
        }
    }
}
