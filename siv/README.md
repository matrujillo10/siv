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
