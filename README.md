# lock-rules

Shows what a change did to `Cargo.lock`, and fails on the parts that need a person. It reads two lockfiles and
nothing else: no network, no compiling.

```console
$ lock-rules --base origin/main
~ hyper 1.12.0 -> 1.13.1
+ rand 0.10.0 (via hyper)
! rand: now compiled in 2 versions, 0.9.2 and 0.10.0
lock-rules: 2 change(s), 1 problem(s)
```

## Install

```bash
cargo binstall lock-rules     # a prebuilt binary, once the crate is on crates.io
cargo install --locked --git https://github.com/kaeawc/lock-rules
```

Or unpack `lock-rules-<target>-v<version>.tar.gz` from a [release](https://github.com/kaeawc/lock-rules/releases):
Linux (static, x86-64 and ARM) and macOS (Apple silicon), each with a `.sha256`.

## Use

```bash
lock-rules                                    # the file on disk against HEAD
lock-rules --base origin/main                 # ... against another commit
lock-rules --base v1.0.0 --head v1.1.0        # two commits
lock-rules --lock desktop/Cargo.lock          # another lockfile
lock-rules --allow-duplicate syn              # accept a second version of one crate
```

| Line | Meaning |
| --- | --- |
| `+` `-` `~` | Added, removed, changed version |
| `+ ... (direct)` `(via a, b)` | An added crate is a direct dependency of one of yours, or is reached from the direct ones named; more than three are cut to `and N more` |
| `! ... the checksum changed but the version didn't` | The same release now has other contents |
| `! ... now compiled in 2 versions` | The change added a duplicate; ones already there don't count |
| `! ... comes from a new source` | A registry or git repository the old lockfile didn't use |

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Nothing needs a person |
| 1 | Something does |
| 2 | Can't compare: no such commit or file, a lockfile version other than 3 and 4, or a `dependencies` entry in the new lockfile that matches no package or several |

## Limits

- It doesn't know about advisories, licenses or bans. Keep
  [cargo-deny](https://embarkstudios.github.io/cargo-deny/) on every dependency change.
- The lockfile doesn't say whether a dependency is for dev, build or one platform, so all of them count when naming what brought a crate in.
- A crate reached only through a `[replace]` isn't explained.
- The first registry or git source in a lockfile that had none isn't reported.

## License

MIT or Apache-2.0, at your option.
