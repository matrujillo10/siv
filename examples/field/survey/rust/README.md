# Catch a Cargo member silently missing shared lints

A crate can inherit the workspace edition and still miss every shared lint.
[Cargo requires an opt-in](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/doc/book/src/reference/workspaces.md#L246-L273).
In a separate Cargo 1.95 check on a copy of the [fixture](fixture/Cargo.toml),
we added an empty `crates/tools/src/lib.rs` and put
`pub fn message() -> String { std::string::String::new() }` in
`crates/store/src/lib.rs`. We ran `cargo check --offline -p store`.
Removing the package’s two-line lint declaration silenced
`unused_qualifications`. Both versions compiled.

[The rule](policy/rules/workspace_lints.siv) requires each selected package to
make a choice when the root declares `workspace.lints`. It can inherit via
`[lints]` and `workspace = true`, configure local lints, or explicitly opt out
with an empty table. This follows the distinction in Cargo’s
[`missing_lints_inheritance` documentation](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/doc/book/src/reference/lints.md#L132-L168).
See the [repair guide](policy/docs/workspace_lints.md) for uniform inheritance.

## Run it

Use Python 3.11+, Z3 and the [source CLI](../../README.md#select-the-source-cli)
on PATH. Run from the SIV repository root. The first command works offline.
The others stream pinned GitHub archives and read only manifests as inputs.
The driver never runs Cargo or upstream code.

```bash
python3 examples/field/survey/run.py rust
python3 examples/field/survey/run.py rust --repo rerun-io/rerun
python3 examples/field/survey/run.py rust --all --json
```

In a temporary copy, the driver removes exactly the indicated lint table
and checks that every other parsed TOML value is unchanged. All nine edits
added one finding each. The cold and cached results agreed, the uncached
rerun reproduced the edit, and restoration recovered the original findings.
The [case definitions](case.py) pin the subjects and every original hit.

## What the manifests show

Project links point to the shared settings. The last column links to the
declaration removed in each replay. Local includes the single explicit
empty table in Cargo.

| Workspace | Manifests | Members | Inherit | Local | Missing | Opt-in removed |
|---|---:|---:|---:|---:|---:|---|
| [DataFusion](https://github.com/apache/datafusion/blob/d3c357d36c0d046d6e5f10c73ae9fb518bf86a46/Cargo.toml#L198) | 52 | 51 | 51 | 0 | 0 | [datafusion](https://github.com/apache/datafusion/blob/d3c357d36c0d046d6e5f10c73ae9fb518bf86a46/datafusion/core/Cargo.toml#L22-L26) |
| [Ruff](https://github.com/astral-sh/ruff/blob/77fde8a7b75657f4f406f9576d02bc00b9391637/Cargo.toml#L263) | 58 | 56 | 51 | 5 | 0 | [ruff_linter](https://github.com/astral-sh/ruff/blob/77fde8a7b75657f4f406f9576d02bc00b9391637/crates/ruff_linter/Cargo.toml#L85-L86) |
| [uv](https://github.com/astral-sh/uv/blob/26bb5c78b06c26b55bf29f766eeb5ab703ad0f1d/Cargo.toml#L440) | 94 | 91 | 91 | 0 | 0 | [uv](https://github.com/astral-sh/uv/blob/26bb5c78b06c26b55bf29f766eeb5ab703ad0f1d/crates/uv/Cargo.toml#L14-L15) |
| [Bevy](https://github.com/bevyengine/bevy/blob/b75b68ad83f3418e1d5d8055312f72b01b346c1e/Cargo.toml#L54) | 104 | 89 | 86 | 3 | 0 | [bevy_ecs](https://github.com/bevyengine/bevy/blob/b75b68ad83f3418e1d5d8055312f72b01b346c1e/crates/bevy_ecs/Cargo.toml#L162-L163) |
| [Rerun](https://github.com/rerun-io/rerun/blob/5283a98b9479931e5fe5038394fc71a1202e1867/Cargo.toml#L718) | 176 | 174 | 145 | 0 | 29 | [rerun](https://github.com/rerun-io/rerun/blob/5283a98b9479931e5fe5038394fc71a1202e1867/crates/top/rerun/Cargo.toml#L17-L18) |
| [Cargo](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/Cargo.toml#L132) | 660 | 28 | 27 | 1 | 0 | [cargo](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/Cargo.toml#L307-L308) |
| [rust-analyzer](https://github.com/rust-lang/rust-analyzer/blob/fbe7817207cf3e3163db4a1255bd5fad30cf91bd/Cargo.toml#L174) | 51 | 46 | 46 | 0 | 0 | [rust-analyzer](https://github.com/rust-lang/rust-analyzer/blob/fbe7817207cf3e3163db4a1255bd5fad30cf91bd/crates/rust-analyzer/Cargo.toml#L115-L116) |
| [Tokio](https://github.com/tokio-rs/tokio/blob/a5f315c9d0f1b2ab1e382e5db2bcfbf680f964b7/Cargo.toml#L28) | 13 | 10 | 10 | 0 | 0 | [tokio](https://github.com/tokio-rs/tokio/blob/a5f315c9d0f1b2ab1e382e5db2bcfbf680f964b7/tokio/Cargo.toml#L203-L204) |
| [Zed](https://github.com/zed-industries/zed/blob/a83ce67129ca2ba66addf5f5707cd2aa775f9f5b/Cargo.toml#L1012) | 256 | 248 | 247 | 1 | 0 | [zed](https://github.com/zed-industries/zed/blob/a83ce67129ca2ba66addf5f5707cd2aa775f9f5b/crates/zed/Cargo.toml#L10-L11) |
| **Total** | **1,464** | **793** | **754** | **10** | **29** | |

**Why local choices matter.** Cargo’s [test library](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/crates/build-rs-test-lib/Cargo.toml#L13-L14)
documents its empty table. [Bevy](https://github.com/bevyengine/bevy/blob/b75b68ad83f3418e1d5d8055312f72b01b346c1e/Cargo.toml#L93-L104)
copies settings to change how examples are checked.
[Ruff](https://github.com/astral-sh/ruff/blob/77fde8a7b75657f4f406f9576d02bc00b9391637/crates/ruff_annotate_snippets/Cargo.toml#L29-L40)
preserves another project's lints and [Zed](https://github.com/zed-industries/zed/blob/a83ce67129ca2ba66addf5f5707cd2aa775f9f5b/tooling/perf/Cargo.toml#L9-L15)
customizes a performance tool. Requiring inheritance everywhere would flag
all ten additional packages.

**Why Rerun initially fails.** All 29 missing tables belong to unpublished
[examples](https://github.com/rerun-io/rerun/blob/5283a98b9479931e5fe5038394fc71a1202e1867/examples/rust/minimal/Cargo.toml#L1-L17).
The [workspace includes them](https://github.com/rerun-io/rerun/blob/5283a98b9479931e5fe5038394fc71a1202e1867/Cargo.toml#L16-L23)
but [Rerun’s own check exempts them](https://github.com/rerun-io/rerun/blob/5283a98b9479931e5fe5038394fc71a1202e1867/scripts/lint.py#L1808-L1812).
These findings show where the example policy covers more packages than
upstream intends. The driver preserves the full **29 → 30 → 29** result.

To adopt Rerun’s convention in a separate consumer, narrow the
[binder](siv/binder.siv) as shown and set
`use cargo.workspace_lints(allow_local: false)` in
[siv/ruleset.siv](siv/ruleset.siv). In a separate replay, all 145 selected
members passed and removing the same opt-in produced one finding.

```siv
binder workspace {
  bind members: cargo.Package
    where not starts_with(path, "examples/rust/")
    as Workspace.Member
}
```

## Scope

The [extractor](extractor/extract.py) uses `tomllib` on the root and
explicit members only. Root packages count. Virtual roots, unrelated test
manifests and implicit path dependencies stay outside the population.
It supports literal relative paths, `*` and `?` within path components,
and literal exclusions such as [uv-trampoline](https://github.com/astral-sh/uv/blob/26bb5c78b06c26b55bf29f766eeb5ab703ad0f1d/Cargo.toml#L1-L7).
Unmatched patterns, unsupported globs and malformed selected TOML stop
extraction. Supply all regular Cargo.toml files under one workspace target.
A glob sees only directories with a supplied manifest. A matching directory
without a manifest is invisible here, even if Cargo would reject it.
The root can change every member’s scope, so edits invalidate that target.

Manifest paths identify subjects. Line 1 denotes the whole file because a
missing table has no line of its own. The extractor does not resolve implicit
membership, symlinks, compiled features or actual diagnostic levels. Use
Cargo’s member list to check coverage before adopting this scope.
