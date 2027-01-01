# Opaque timeout checker

The golden set ships `timeout_chain.ordered` as a declarative rule with two
scenarios. SIV runs its SQL implementation and compares the results on
synthesized worlds with Z3. The rule has tier `declarative_exact`.

This directory contains the source for an independent WASI example and an
inert manifest template. SIV rejects attaching a second implementation to a
declarative rule. The CI check creates a disposable copy and changes the
declaration to `opaque rule` there. The checker reads the projected model as
JSON and emits JSON Lines ending with a `done` record. It must pass the valid
scenario and flag the inverted timeouts to earn the `empirical` tier.
Neither implementation detects chains missing a link.

## Repeat the CI check

Build `siv` and `siv-extract-sql` first. With both on `PATH`, Python 3, Z3,
the `wasm32-wasip1` Rust target and the locked crates cached, run this from
the repository root.

```sh
CARGO_NET_OFFLINE=true python3 .github/scripts/check_timeout_wasm.py
```

The script tests the declarative rule, rejects malformed and misdirected
manifests, then certifies and exercises the opaque variant. The variant
starts uncertified even with the same rule name and scenarios. Both runs
test equal timeouts and missing links. The script keeps generated files and
the temporary project outside the checkout.
