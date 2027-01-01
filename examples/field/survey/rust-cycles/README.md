# Reuse the Maven cycle rule for Cargo

One new dependency can close two loops. Cargo’s
[`cargo-util-config`](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/crates/cargo-util-config/Cargo.toml#L13-L18)
already depends on `cargo-util` directly and through
[`cargo-util-terminal`](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/crates/cargo-util-terminal/Cargo.toml#L17).
If the utility crate starts using the configuration crate, neither can
build first. SIV points to **four declarations** across three manifests.
The new declaration appears once, even though both loops use it.

```text
cargo-util → cargo-util-config → cargo-util
cargo-util → cargo-util-config → cargo-util-terminal → cargo-util
```

The [Maven example](../java/README.md) and this example load the
[same rule file](../java/policy/rules/no_cycles.siv) through
[local dependencies](siv/deps.toml). Each project supplies its own
[binder](siv/binder.siv) and [extractor](extractor/extract.py). Both map
a dependency declaration to `Build.Dependency`. The `precedes` relation
links a declaration to the next one along a path. The rule rejects any
declaration that can reach itself.

## Try it

Use Python 3.12, Z3 and the [source CLI](../../README.md#select-the-source-cli)
on PATH. Run from the SIV repository root. The first two commands work
offline. The others stream pinned GitHub archives and select `Cargo.toml`
files. The driver runs neither Cargo nor the upstream projects.

```bash
python3 examples/field/survey/run.py rust-cycles
siv --project examples/field/survey/rust-cycles test --integration
python3 examples/field/survey/run.py rust-cycles --repo rust-lang/cargo
python3 examples/field/survey/run.py rust-cycles --all --json
```

In the local fixture the [CLI](fixture/crates/cli/Cargo.toml) refers to
the API as `wire`. The [workspace](fixture/Cargo.toml) connects that alias
to the API crate. Adding `cli = { path = "../cli" }` to the
[API](fixture/crates/api/Cargo.toml) closes the loop. Both findings point
to line 6, one in each crate.

## Why development dependencies differ

[Cargo allows cycles through development dependencies](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/doc/book/src/reference/resolver.md#L517-L526).
It can build the library first, then the helper that uses it, then the
library’s tests. The [development case](siv/integration/dev.toml) passes.
Moving the return edge to [normal dependencies](siv/integration/runtime.toml)
flags both declarations. The Maven sorter includes test-scoped
dependencies when ordering projects. The two extractors supply different
edges to the same policy.

## Pinned results

| Repository | Manifests | Local dependencies | Edited manifest | New findings |
|---|---:|---:|---|---:|
| [Cargo](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/Cargo.toml#L28-L42) | 660 | 33 | [cargo-util](https://github.com/rust-lang/cargo/blob/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b/crates/cargo-util/Cargo.toml#L10) | 4 |
| [Ruff](https://github.com/astral-sh/ruff/blob/77fde8a7b75657f4f406f9576d02bc00b9391637/Cargo.toml#L1-L26) | 58 | 325 | [ruff_text_size](https://github.com/astral-sh/ruff/blob/77fde8a7b75657f4f406f9576d02bc00b9391637/crates/ruff_text_size/Cargo.toml#L13) | 2 |

Both original graphs passed. The [cases](case.py) pin all expected
locations. In Cargo, line 11 of the edited file closes both paths above.
In Ruff, adding `ruff_source_file` at line 14 creates a direct loop with
[its existing dependency on `ruff_text_size`](https://github.com/astral-sh/ruff/blob/77fde8a7b75657f4f406f9576d02bc00b9391637/crates/ruff_source_file/Cargo.toml#L16).
The driver reproduces the edited findings without cache and restores
the original verdicts.

## Coverage

The extractor follows required top-level `dependencies` and
`build-dependencies` with a path to a different workspace member.
Inherited paths start at the workspace root. Local paths start at the
declaring manifest. Only the root package and explicit members count.
Membership supports literal directories, whole-segment `*` and literal
exclusions. An [explicit member](siv/integration/explicit_member.toml)
still counts when it also appears under an exclusion. Supply all manifests in one target so an edit to the workspace
can invalidate every dependent declaration.

Development, optional and target-specific dependencies, implicit members,
patches and registry resolution stay outside the graph. A pass covers this
subset only. Compare it with your resolved Cargo graph before adoption.
The ID includes the path, section and dependency key. Python’s `tomllib`
provides no line numbers, so this example parses successive prefixes until
the entire dependency value is present. This locates multiline values at
the end of the declaration and can be slow on large manifests.
