# Optional timeout checker

The golden set runs the declarative `timeout_chain.ordered` rule with SQLite.
With Z3, `test-l2` checks its two scenarios and the SMT/SQL agreement.
The default tier is `declarative_exact`. No WASM module or active backend
manifest is shipped in this directory.

Earlier copies with an active checker ran two implementations by default.
The new default drops that comparison. Its `declarative_exact` tier describes
the remaining implementation. Neither mode can check a chain missing a link.
With no matching chains, `run --strict-coverage` makes this rule report
`NO_EVIDENCE`. Check the rule itself because other rules can also cause exit 2.

## Try the second implementation

Work in a disposable copy of the source tree. Build the host CLI from the
repository root first. Use the host toolchain for SIV itself. The standalone
checker has its own Cargo workspace and lockfile. Its build needs a Rust
toolchain with `wasm32-wasip1` already installed and the locked crates
available offline. The example below uses a preinstalled rustup toolchain
named `stable` for this one build. Choose an installed toolchain with that
target if yours has a different name. Pin the actual version in your build
records. These instructions do not promise byte-identical output.

From the root of a fresh copy, run this block in a POSIX shell.

```sh
(
  set -eu
  pkg=examples/golden-set/packages/timeout-chain
  dir="$pkg/backends/wasm-timeout-checker"
  out=$(mktemp -d)
  test ! -e "$dir/backend.toml"
  test ! -e "$dir/checker.wasm"
  cargo +stable build --frozen --release --target wasm32-wasip1 \
    --manifest-path "$dir/Cargo.toml" --target-dir "$out"
  module="$out/wasm32-wasip1/release/wasm-timeout-checker.wasm"
  test -s "$module"
  cp "$module" "$dir/checker.wasm"
  cp "$dir/backend.template.toml" "$dir/backend.toml"
  ./target/debug/siv --project "$out" test-l2 "$pkg"
)
```

Copy the manifest last. SIV discovers `backend.toml` automatically. An active
manifest with a missing module causes an error. The template alone is inert.

Check for two passing scenarios, `wasm-timeout-checker`, `tier=differential`
and zero false positives, false negatives and errors. Certification belongs
to the project passed to `--project`. For the golden set itself, repeat
`test-l2` with `--project examples/golden-set/project` in the disposable copy.
An enabled checker starts as `uncertified` there until its own certification.
Recheck after changing the module. Discard the disposable copy after use.

The optional module reads JSON from stdin and emits JSON Lines, ending with
one `done` record. Keep generated files outside source distributions, including
archives made by walking the filesystem. Review the applicable notices before
redistributing any build.

## Repeat the CI check locally

Build `siv` and `siv-extract-sql` first. With both on `PATH`, Python 3, Z3,
the WASI target and the locked crates available, run this from a clean root.

```sh
CARGO_NET_OFFLINE=true python3 .github/scripts/check_timeout_wasm.py
```

The check builds the guest in a temporary directory and tests both modes.
It also activates a broken template there to verify that SIV rejects it.
The normal workflow requests `wasm32-wasip1` for Rust 1.95.0 on Linux.
A fresh runner needs access to the locked crates or a populated Cargo cache.
The check leaves the checkout in declarative mode.
