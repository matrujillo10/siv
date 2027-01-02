# SIV checks its own Cargo workspace

[The architecture](../docs/architecture.md) puts `siv-ir` at layer zero and
requires an acyclic graph. An agent onboarding this repository can start with
[discover-rules](../skills/discover-rules/SKILL.md). The four checks here use
one [extractor](cargo/extract.py) and [binder](binder.siv).

| Rule | What fails | Where to look |
| --- | --- | --- |
| [core.ir_present](architecture/contracts.siv) | The shared contract package disappeared | Workspace members and the crate name |
| [core.ir_is_a_leaf](architecture/contracts.siv) | `siv-ir` depends on a local workspace package | Dependencies in `crates/siv-ir/Cargo.toml` |
| [core.extractors_use_sdk](architecture/contracts.siv) | A first-party extractor loses its direct SDK dependency | `stdlib/*/Cargo.toml` and the `siv-extract-` prefix |
| [arch.no_import_cycles](../stdlib/rulesets/code/rules/no_import_cycles.siv) | A package can reach itself through one or more dependency edges | Manifests of each package in the cycle |

## Run from the source checkout

Use the pinned Rust toolchain, Python 3.11+ for `tomllib`, and Z3 on PATH.
Review the local extractor before running it. The checks execute no Cargo
build scripts during extraction.

```bash
cargo build --locked -p siv-cli
./target/debug/siv certify siv/cargo
./target/debug/siv certify siv/architecture
./target/debug/siv check --strict
./target/debug/siv run
python3 siv/check.py ./target/debug/siv
```

The last command compares workspace edges with `cargo metadata`. Then it
adds a forbidden dependency in a temporary copy, introduces a cycle,
compares cached and fresh verdicts, and restores the passing state.
It also adds a temporary opaque backend over the Cargo graph, checks
reuse on unchanged input, edits the backend, and compares fresh,
cached and `--no-cache` findings. The original manifests stay intact. The missing-crate case also has a
[negative scenario](architecture/l2/scenarios/missing.siv).

## Scope

One `per_target` input covers the workspace because changing a dependency
alias at the root can change another manifest's meaning. The filename glob
matches manifests at every depth. Only explicitly listed members are parsed
alongside the root. Missing members, unresolved inherited keys and mismatched
local paths stop extraction. This repository uses literal member paths.

The graph includes direct normal and build dependencies across configurations,
including optional ones. It excludes dev dependencies, external transitives,
patches and replacements. Edges join package names and a manifest is the unit
of attribution, reported at line 1. These rules cannot prove that a particular
feature combination is buildable or that individual Rust modules obey a
layering policy. Use Cargo and the Rust tests alongside these checks.

## What the alias example costs

We checked [5392722](https://github.com/matrujillo10/siv/tree/5392722ce6a4650474290e6c82d0292f25860e71)
and a disposable copy containing one extra build dependency. In
`crates/siv-ir/Cargo.toml` we appended the following lines.

```toml
[build-dependencies]
helper = { package = "siv-process", path = "../siv-process" }
```

The extractor reads the package identity behind the alias. SIV checked 43
files and all four rules in each run. Only `core.ir_is_a_leaf` failed on
the edit. The original passed. These trials measure a run with a fresh
project cache and an immediate repeat using the same release CLI and
[host](../examples/field/survey/history.md#measurement-method).
We ran `siv run --profile --format json`, timing startup through JSON
parsing, after copying the source tree each time.

| Input | Violations | First five runs (ms) | Corresponding repeats (ms) |
|---|---:|---|---|
| Original | 0 | 220.92, 186.08, 184.83, 232.11, 190.14 | 117.78, 102.26, 68.49, 69.15, 67.85 |
| Local edit | 1 | 247.56, 363.09, 177.73, 229.69, 194.34 | 69.39, 68.99, 70.37, 67.16, 100.88 |

The medians were 190 ms and 69 ms on the original, 230 ms and 69 ms
on the edited copy. We introduced that dependency only in the control copy.
