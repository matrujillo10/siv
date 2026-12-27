<img src="docs/assets/siv-logo.svg" width="400" alt="SIV — System Invariant Verification">

# SIV · System Invariant Verifier

[![Rust toolchain 1.95.0](docs/assets/toolchain.svg)](rust-toolchain.toml)
[![Python demo requires Python 3.10 or newer](docs/assets/demo.svg)](examples/no-io-in-tx/extractors/python-transactions/README.md)
[![Z3 for siv verify](docs/assets/verify.svg)](docs/tutorial.md#5-check-the-rule-with-z3)

**Check your system against your rules. Check your rules against each other.**

SIV checks [`.siv` rules](docs/spec/siv-language.md) against facts extracted from code and configuration.
It can also use Z3 to find conflicts between rules within a bounded model.

[Try it](#try-it) · [Read a rule](#what-makes-a-rule-reusable) · [How it works](#how-it-works) · [Inventory sync](#what-if-the-write-needs-the-http-response) · [Timeouts](#can-a-gateway-time-out-before-its-worker) · [Examples and guides](#examples-and-guides)

## Why does checkout reach S3?

In the [checkout fixture](examples/no-io-in-tx/extractors/python-transactions/l2/fixtures/large/input/app/billing/orders.py), `OrderService.place()`
keeps the transaction open through the audit upload. If checkout already holds
a database connection, a slow upload delays its release. Concurrent uploads can
exhaust the pool.

| Step | Source | Call |
| --- | --- | --- |
| 1 | [orders.py:15](examples/no-io-in-tx/extractors/python-transactions/l2/fixtures/large/input/app/billing/orders.py#L15) | `with SessionLocal.begin() as session:` |
| 2 | [orders.py:17](examples/no-io-in-tx/extractors/python-transactions/l2/fixtures/large/input/app/billing/orders.py#L17) | `self.finalize(order)` |
| 3 | [orders.py:20](examples/no-io-in-tx/extractors/python-transactions/l2/fixtures/large/input/app/billing/orders.py#L20) | `super().audit(order)` |
| 4 | [base.py:7](examples/no-io-in-tx/extractors/python-transactions/l2/fixtures/large/input/app/billing/base.py#L7) | `storage.upload(f"audit/{order.id}", b"")` |
| 5 | [storage.py:6](examples/no-io-in-tx/extractors/python-transactions/l2/fixtures/large/input/app/infra/storage.py#L6) | `client.put_object(Bucket="orders", Key=key, Body=data)` |

[The rule](examples/no-io-in-tx/rules/no_io_in_tx.siv) flags paths from a transaction
to external I/O that skip every recognized post-commit boundary.

## Install SIV 0.1.1

The [release](https://github.com/matrujillo10/siv/releases/tag/v0.1.1) includes the CLI, three standard extractors, examples,
checksums and platform guides. No Rust toolchain or checkout is required.

**Apple Silicon** · Review the [Homebrew tap](https://github.com/matrujillo10/homebrew-tools) and run

```sh
brew install matrujillo10/tools/siv && siv --version
```

For a manual installation, follow `INSTALL-macos.md` in the release. The ZIP
is signed and notarized. Use an internet connection on first launch.

**Debian 12 amd64** · Download the local package and matching checksum
from the release into an empty directory. Compare the digest with a trusted
copy. In that directory, run

```sh
sha256sum -c sivlang_0.1.1-1_amd64.deb.sha256 &&
  sudo apt install ./sivlang_0.1.1-1_amd64.deb &&
  /usr/bin/siv --version
```

Review APT’s changes before confirming. See `INSTALL-debian.md` for the SQL
example. Tested under amd64 emulation on Debian 12.15.

## Try it

The following exercise uses a source checkout and a local debug build.

[Step-by-step tutorial](docs/tutorial.md) · [Need the source or build tools? Start here.](docs/tutorial.md#1-build-the-cli)

From the repository root, use Rust and Cargo ([pinned toolchain](rust-toolchain.toml))
and `python3` 3.10 or newer. This example reads Python source without running the app.
You can run it without Django, boto3, AWS credentials or Z3. Use Bash or Zsh.

First compare the extractor output with the [expected facts](examples/no-io-in-tx/extractors/python-transactions/l2/fixtures/large/expected.facts.jsonl).
This checks all three fixtures, including the path shown above. Then run the
rule on a practice copy. The quickstart uses the same [S3 helper](examples/no-io-in-tx/quickstart/app/storage.py)
with a shorter Django transaction so you can change one line.

```bash
cargo build --locked -p siv-cli
./target/debug/siv test-l2 examples/no-io-in-tx/extractors/python-transactions
demo=$(mktemp -d)
cp -R examples/no-io-in-tx "$demo/"
project="$demo/no-io-in-tx/quickstart"
printf '%s\n' "$project/app/checkout.py"
./target/debug/siv --project "$project" run --strict-coverage
```

**Expect exit 0 from the extractor test and exit 1 from the rule check.** The report points to the start of the transaction in `app/checkout.py:6`.
Here is the verdict line from the CLI.

```text
  [FAIL] reliability.no_io_in_tx (L2: declarative_exact, 2 entities)
```

[checkout.py](examples/no-io-in-tx/quickstart/app/checkout.py) saves the order and
immediately calls `upload`. Defer that call until commit with Django’s
`on_commit` hook. Change line 9 or [apply the edit from the terminal](docs/tutorial.md#3-defer-the-upload).

```diff
 @transaction.atomic
 def place(order):
     order.save()
-    upload(f"audit/{order.id}", b"")
+    transaction.on_commit(lambda: upload(f"audit/{order.id}", b""))
```

Run the check again and inspect the extracted facts.

```bash
./target/debug/siv --project "$project" run --strict-coverage
./target/debug/siv --project "$project" facts --stats
```

The CLI now reports a pass and exits 0.

```text
  [PASS] reliability.no_io_in_tx (L2: declarative_exact, 2 entities)
```

**Check the evidence.** Look for `entities=6 relations=5` in the statistics.
The hook adds one node and replaces one direct call with two links.
In both reports, `2 entities` means SIV checked two pairs. It compared one
transaction with each call the extractor marks as I/O, `boto3.client` and `put_object`.

`--strict-coverage` blocks a pass with zero or unknown coverage. It can still miss a call
between files in separate extraction targets. [Inspect the facts](docs/tutorial.md#4-check-the-evidence)
and [review the blind spots](examples/no-io-in-tx/extractors/python-transactions/README.md#known-blind-spots).

For the [three-case shop](docs/tutorial.md#try-the-three-case-shop), run
`./target/debug/siv --project examples/no-io-in-tx/example-project run --strict-coverage`.
Expect seven findings across three transactions (exit 1). Here the S3 call exports invoices.

## How it works

<img src="docs/assets/siv-flow.webp" width="600" alt="Conceptual diagram. SIV extracts facts from code and configuration, checks a rule against them and reports a verdict.">

*Visual metaphor for `siv run`. The illustration is neither a screenshot nor CLI output.*

1. **Extract facts.** The [Python extractor](examples/no-io-in-tx/extractors/python-transactions/)
   reads the files in [one target](examples/no-io-in-tx/quickstart/siv/runtime.toml)
   so it can follow the call across modules.
2. **Apply the rule.** The [binder](examples/no-io-in-tx/quickstart/siv/binder.siv)
   maps post-commit hooks to `AsyncBoundary`. The rule looks for a path from
   a transaction to external I/O that avoids every such boundary.
3. **Read the report.** Both findings point to the transaction at
   `app/checkout.py:6`. After the edit, the path crosses a boundary and the rule passes.

## What makes a rule reusable?

The [transaction rule](examples/no-io-in-tx/rules/no_io_in_tx.siv) works without naming Django or S3.
Its `invariant` describes forbidden paths in a [graph of calls](examples/no-io-in-tx/metamodel.siv).

```siv
invariant {
  for tx: CallNode,
      io: CallNode
  when tx.kind == "tx_scope"
   and io.kind == "external_io"
  forbid tx.reaches(io,
    via: calls,
    avoiding: AsyncBoundary)
}
```

| Keyword | How to read this rule |
| --- | --- |
| `for` | Take each pair of call nodes. Name them `tx` and `io`. |
| `when` | Keep pairs where `tx` is a transaction and `io` is an external operation. |
| `forbid` | Reject even one path between them that bypasses the hook. |

Another extractor can reuse this rule by supplying the same concepts.
The quickstart [loads the package](examples/no-io-in-tx/quickstart/siv/deps.toml)
and enables the rule by name in [`ruleset.siv`](examples/no-io-in-tx/quickstart/siv/ruleset.siv).

```siv
ruleset checkout {
  use reliability.no_io_in_tx
}
```

<details>
<summary>Try one edit to the rule</summary>

After the quickstart passes, open `$demo/no-io-in-tx/rules/no_io_in_tx.siv`
in your practice copy. Remove `, avoiding: AsyncBoundary` from the `reaches` call.
Keep the closing parenthesis and rerun the check.

```bash
./target/debug/siv --project "$project" run --strict-coverage
```

Expect `FAIL` (exit 1). The rule now follows calls through the hook, so even the
deferred upload breaks it. Undo the edit and rerun to get `PASS` (exit 0).

</details>

## Which check should I run?

Run these commands from the repository root in the same terminal as the quickstart.
Cargo built a local executable without adding `siv` to your `PATH`.
The `--project "$project"` argument selects your practice copy and its fact database.

| Question | Command for the practice copy |
| --- | --- |
| Does this project violate a rule? | `./target/debug/siv --project "$project" run --strict-coverage` |
| What did the extractor find? | `./target/debug/siv --project "$project" facts --stats` |
| Can the rules coexist within the chosen scope? (requires Z3) | `./target/debug/siv --project "$project" verify --strict` |
| Can I adopt a rule in a repo that already violates it? | `./target/debug/siv --project "$project" baseline freeze` records today's violations in `siv/baselines/`. `run` then reports them as non-blocking `BASELINED` and fails any new one. `baseline prune` drops fixed ones and `baseline check --against origin/main` fails a PR that grows a baseline. See [ADR-013](docs/adr/013-monotonic-baselines.md). |

A consistent rule can catch a bug. [Try both checks on the same code](docs/tutorial.md#5-check-the-rule-with-z3).

## What if the write needs the HTTP response?

The audit upload can wait until commit. An inventory update needs the warehouse quantity
**before** it can save. In [sync_stock](examples/no-io-in-tx/inventory-sync/app/inventory.py),
the transaction reaches [requests.get](examples/no-io-in-tx/inventory-sync/app/warehouse.py)
through `fetch_stock`.

**Both diagrams assume a backend that supports `SELECT FOR UPDATE`.** The row
can stay locked throughout the HTTP request. On SQLite, Django ignores
`select_for_update()`.

[Open the static PNG](docs/assets/inventory-sync.png) · [Open the GIF (3.83 s, plays once)](docs/assets/inventory-sync.gif)

<img src="docs/assets/inventory-sync.gif" alt="Inventory sync diagram. FAIL (exit 1) at inventory.py:16 because the transaction reaches requests.get through fetch_stock. Fetch first, then enter atomic at line 17 and call apply_snapshot. PASS (exit 0) with no recognized external I/O reachable in the extracted graph from that transaction.">

*Diagram of the example, not CLI output. “DB only” describes the illustrated path.
SIV reads the source without calling the warehouse or checking database locks.*

[Try the edit and inspect the facts](docs/tutorial.md#move-an-external-http-read-out-of-a-database-transaction).
The same rule still checks one pair. A pass cannot tell you whether the snapshot
is fresh or the update is consistent.

## Can a gateway time out before its worker?

A gateway can give up after 3 seconds while its worker keeps going.
[`timeout_chain.ordered`](examples/golden-set/packages/timeout-chain/rules/ordered.siv)
uses `assert` to say what **must hold** for each connected chain.

```siv
invariant {
  for worker: Worker,
      gateway: Gateway,
      ingress: Ingress
  when gateway.fronts(worker)
   and ingress.exposes(gateway)
  assert worker.timeout_ms
       < gateway.timeout_ms
       < ingress.timeout_ms
}
```

`when` selects chains where the gateway fronts the worker and the ingress exposes that gateway.
`assert` requires each timeout to be longer than the one before it.
Even a tie breaks the rule.

| Timeout | [PASS](examples/golden-set/packages/timeout-chain/l2/positive/valid_timeouts.siv) | [FAIL](examples/golden-set/packages/timeout-chain/l2/negative/inverted_timeouts.siv) |
| --- | ---: | ---: |
| Worker | 1 s | **5 s** |
| Gateway | 3 s | 3 s |
| Ingress | 10 s | 10 s |

With Z3 on your `PATH`, run the packaged scenarios from the repository root.

```bash
./target/debug/siv --project "$(mktemp -d)" test-l2 \
  examples/golden-set/packages/timeout-chain
```

Both tests print `[scenario PASS]`. The second succeeds because the rule rejects
the inverted timeouts (`expected=FAIL, actual=FAIL`).

The default example runs only the declarative rule. Its `declarative_exact`
tier covers that implementation alone. To compare a second implementation,
[build the optional WASM checker](examples/golden-set/packages/timeout-chain/backends/wasm-timeout-checker/README.md)
in a disposable copy. The combined tier starts at `uncertified` and becomes
`differential` after a successful `test-l2` in that project.

These scenarios test the rule directly. The [topology JSON extractor](examples/golden-set/extractors/topology-json-extractor/README.md)
reads [sample files](examples/golden-set/project/topology/) using a small reference schema.
It neither queries a live cluster nor models full orchestrator or runtime state. Missing links can
hide violations. This check cannot establish actual latency or reliability.

<details>
<summary>What if a link is missing?</summary>

If `fronts` or `exposes` is missing, that chain never matches `when`.
With no matching chains, `siv run` can report `PASS` with zero evaluations.
[`--strict-coverage`](crates/siv-runner/src/aggregator.rs) changes that verdict to
`NO_EVIDENCE`. If one valid chain remains, the rule can still pass while missing
a violation in another chain.

The [full Golden Set test](crates/siv-runner/tests/run_project_tests.rs) checks
the overall strict-coverage result (`NO_EVIDENCE`, exit 2). It doesn't test
missing links.

</details>

## Report formats

`siv run` prints the Guarantee Report: what passed, how many entities each rule evaluated, the
real L2 tier of each rule and Back-end, opaque rules and their evidence, the L1 consistency
status (`NOT RUN` unless you pass `--l1`) and the blind spots each extractor declares.

```bash
siv run                       # human report (default)
siv run --format json         # the same report, machine-readable
siv run --format sarif > siv.sarif   # SARIF 2.1.0 for code-scanning tools
siv run --l1                  # also check that the rules are consistent with each other (needs z3)
```

The SARIF log has one `error` result per finding, located by a project-relative path
(`%SRCROOT%`) and line. Baselined findings are omitted from `results[]` by default (their counts
stay in `properties.siv.summary` alongside a `note` notification); pass `--include-baselined` to
emit them as unchanged, suppressed results. Rules that are `ERROR` or `NO_EVIDENCE` have no line to
point at, so they appear as tool notifications. The exit code is the same for all three formats.
`--format sarif` works with `siv run` only. See [ADR-011](docs/adr/011-cli-surface.md) and
[ADR-010](docs/adr/010-verdict-aggregator.md).

## Start from your own repository

```bash
siv doctor                    # stacks, tools and what to install
siv doctor --format json      # the same, for scripts and agents
```

`siv doctor` looks at real files (SQL migrations, Kubernetes manifests, Python, TypeScript and Go
projects), within a bounded walk that says when it stopped early. For each surface it finds, it
recommends the matching first-party extractor (`siv-extract-sql`, `siv-extract-k8s`,
`siv-extract-scip` with the SCIP indexer to run in CI), says whether it is on your `PATH` and which
version, prints the install command and a `siv/deps.toml` + `siv/runtime.toml` snippet, and names
the starter ruleset (`siv-stdlib-data`, `siv-stdlib-infra`, `siv-stdlib-code`, in
`stdlib/rulesets/`). The repository's own CI builds the three extractors and certifies every
`stdlib/` package with `siv test-l2`.

A raw relation fact that reaches no relation and no `bind relation` is dropped without an error.
`siv run` counts these per name in the JSON report and warns, with a `did you mean`, when the name
is another spelling of a binding (for example `Workload.has_container` for
`k8s.Workload.has_container`). See [ADR-010](docs/adr/010-verdict-aggregator.md).

## Examples and guides

- **Architecture layers** · [Check a Python service with SCIP](stdlib/examples/code/)
- **Network boundaries** · [NetworkPolicy facts in V1](stdlib/k8s/README.md) · Enforcing inbound and outbound boundaries is a future idea.
- **N+1 queries** · [Dynamic probes proposed for V2](docs/adr/006-dynamic-probes.md)
- **Apply a rule** · [Python transactions](examples/no-io-in-tx/) · [Inventory sync](examples/no-io-in-tx/inventory-sync/) · [Three-case shop](examples/no-io-in-tx/example-project/)
- **Combine policies** · [Tenant isolation](examples/golden-set/packages/multi-tenant/) · [Service timeouts](examples/golden-set/packages/timeout-chain/) · [Golden Set setup](docs/tutorial.md#explore-the-golden-set)
- **Write a check** · [Language](docs/spec/siv-language.md) · [Python extractor SDK](sdk/python/README.md) · [Agent skills](skills/)
- **Explore the design** · [Overview](docs/overview.md) · [Architecture](docs/architecture.md) · [Layer illustration](docs/assets/siv-banner.png) · [Glossary](docs/glossary.md) · [Decisions](docs/adr/) · [Roadmap](docs/roadmap.md)

To report a missed violation, include a minimal source example, the extractor settings,
and the expected and actual verdicts.
