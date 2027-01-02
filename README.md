<img src="docs/assets/siv-logo.svg" width="100%" alt="SIV — System Invariant Verification">

<h1 align="center">Build better systems. <em>Faster.</em></h1>

<p align="center"><strong>Stop repeating the same comments in every code review.</strong><br>
Write them as rules your team, AI agents and CI can enforce.</p>

<p align="center"><a href="#try-it">Quickstart</a> · <a href="#field-studies">Field studies</a> · <a href="#use-siv-in-your-project">Use SIV in your repo</a> · <a href="#install-siv-011">Install</a> · <a href="https://sivlang.com/docs/index.html">Docs</a> · <a href="https://github.com/matrujillo10/siv/releases">Releases</a></p>

> “The order rolled back. Why did we buy a label?”

[Checkout](examples/no-io-in-tx/shipping/app/checkout.py#L8-L16) uses Django’s `on_commit`. The email waits for commit. The purchase happens while Python evaluates the arguments to `partial`.

```python
@transaction.atomic
def ship(parcel):
    parcel.save()
    transaction.on_commit(
        partial(
            email_label,
            buy_label(parcel.pk),
        )
    )
```

The HTTP request lives in [another file](examples/no-io-in-tx/shipping/app/carrier.py#L4-L7). This [rule](examples/no-io-in-tx/rules/no_io_in_tx.siv) checks the whole call path.

```siv
invariant {
  for tx: CallNode, io: CallNode
  when tx.kind == "tx_scope" and io.kind == "external_io"
  forbid tx.reaches(io, via: calls, avoiding: AsyncBoundary)
}
```

[Pass the ID to a callback](examples/no-io-in-tx/shipping/fixed/checkout.py#L8-L17) and buy the label inside it. In a [rollback test](examples/no-io-in-tx/shipping/README.md) with Django, SQLite and a fake carrier, both versions left zero rows. The original sent one purchase request. The fix sent none.

## Try it

Follow the [interactive quickstart](https://sivlang.com/#quickstart) or run the example below. Use a fresh directory with Git, Rust via rustup, a linker, Python 3.10+ and Z3 on your `PATH`. The static check needs neither Django nor a database.

```sh
git clone https://github.com/matrujillo10/siv.git &&
cd siv &&
cargo build --locked -p siv-cli --target-dir target &&
export PATH="$PWD/target/debug:$PATH"
```

SIV executes the [Python extractor](examples/no-io-in-tx/extractors/python-transactions/src/extract.py). Review it first, then run the example in the same shell.

```sh
siv --project examples/no-io-in-tx/shipping run
```

**Expect exit 1.** `reliability.no_io_in_tx` flags the transaction at `app/checkout.py:8` twice. One purchase reaches two operations, `urlopen` and `response.read`.

```sh
python3 examples/no-io-in-tx/shipping/check.py
```

**Expect exit 0.** The [test](examples/no-io-in-tx/shipping/check.py) checks the repair in a temporary copy. Then it removes just `avoiding: AsyncBoundary` from the rule. Both findings return. The extractor can still see the calls beyond the callback. [Review what it can miss](examples/no-io-in-tx/extractors/python-transactions/README.md).

Already using the packaged 0.1.1 CLI? Use its [matching example](https://github.com/matrujillo10/siv/tree/00b169201fac10c0a8cfafe3546e4729f9a58c81/examples/python-layers). The commands here use the current source tree.

## Field studies

[Compare the changes and the rules behind them](https://sivlang.com/#field-studies).

| Project | Change | Result |
|---|---|---|
| [Open Wearables](examples/field/survey/celery/README.md) | A test imported a Celery task that the worker missed at startup. | Both revisions define 34 tasks. The upstream import made the last one reachable. |
| [Apache Dubbo](examples/field/survey/history.md#one-edge-explains-eight-locations) | The upstream fix removed a dependency shared by four build cycles. | Eight declarations flagged before the fix, zero after. |
| [CPython](examples/field/survey/history.md#one-name-hides-a-test) | Two methods in the same class had the same name. The second hid the first. | The rule flagged line 3718. Renaming the method cleared it. |
| [TanStack Query](examples/field/survey/typescript/README.md) | We marked one workspace package private in a test copy. | Six unchanged manifests still required it. |
| [Production monorepo](examples/field/production/README.md) | A team ran 210 rules across a Python and TypeScript repo with 11,549 tracked files. Its existing checks still controlled merges. | Median wall time was 9.81 s unchanged and 96.28 s after one Python edit. [See the full measurements](examples/field/production/measurements.md). |

We replayed [nine upstream changes](examples/field/survey/history.md) and ran [51 controlled edits on 49 public projects](examples/field/survey/README.md). Each controlled trial changed a disposable copy and checked the result again after restoring it.

[Run the public examples](examples/field/README.md) on local fixtures or pinned versions of chi, HttpRouter, Express, Starlette and Flask. Change one [Go callback type](examples/field/go-api/README.md) and compile the client. See why [one migration head](examples/field/production/migrations/README.md) can hide a cycle, or how a [Service selector](stdlib/examples/infra/README.md#change-only-the-selector) can expose a container you never edited.

## Use SIV in your project

### Define what AI slop means in your codebase.

Another abstraction. Another duplicate implementation. Another dependency that shouldn’t exist.

Pick one change you would ask a teammate to fix. For example, a service imports a different module’s private database code. The [import rule](examples/python-layers/policy/rules/module_imports.siv) flags the dependency. Calling the other module’s service passes.

Give your agent the [discover-rules skill](skills/discover-rules/SKILL.md) or use it as a checklist. Ask for one failing change, one acceptable fix and a case the rule would miss. Review those examples before adding the rule to CI.

| Review comment | Example rule |
|---|---|
| “Move the upload after commit.” | [External I/O](examples/no-io-in-tx/rules/no_io_in_tx.siv) inside a transaction must cross an async or post-commit boundary. |
| “Will a clean worker load this task?” | [Trace imports](examples/field/survey/celery/README.md) from the worker entry point to every task definition. |
| “We fixed this in the last PR.” | A [temporal complexity rule](examples/field/python-complexity/README.md) catches a regression from 12 to 13 even when a baseline still allows 15. |
| “You updated the wrong guide.” | [Match the feature key](examples/field/production/changes/README.md) and require an edit beyond whitespace in the corresponding guide. |
| “How does the service know the pod is ready?” | [Containers](stdlib/rulesets/infra/rules/serving_workloads_have_readiness_probe.siv) in a workload selected by a Kubernetes Service need a readiness probe. Init containers are excluded. |

### Run the same checks locally and in CI

Start with `siv doctor` to find available extractors and rules. Once the project is configured, use these commands from the repository root.

| Where | Command | What it checks |
|---|---|---|
| Local development or a coding agent | `siv run` | The working tree. |
| Git pre-commit hook | [`siv run --staged`](docs/reference/cli.md#comparing-source-snapshots) | The Git index. An unstaged fix can’t hide a staged regression. |
| CI | `siv run` | A clean checkout of the proposed change. Fetch the comparison base for temporal rules and use the same base locally. |

Compare the reported file and subject counts with what you expected. A [baseline](docs/reference/baselines.md) can hold existing debt while blocking new violations.

Suppose a function’s complexity drops from 15 to 12. A frozen ceiling of 15 still accepts 13. The [Python complexity example](examples/field/python-complexity/README.md) adds a rule that compares the function with the pull request base and rejects that increase.

### How a rule gets its inputs

[Extractors](sdk/python/README.md) read code, schemas and configuration. A [binder](examples/python-layers/siv/binder.siv) maps the facts into the [model](examples/python-layers/policy/metamodel.siv) your [`.siv` rules](docs/spec/siv-language.md) use. In the [SQL example](examples/python-layers/README.md), a call to `conn.execute()` becomes a `Query` with `layer = "service"`.

A rule can span languages. If you rewrite a Python service in Go, map the Go extractor’s dependencies to the same model to keep the import rule.

[Write an extractor](skills/create-extractor/SKILL.md) · [Write a rule](skills/create-rule/SKILL.md) · [Apply a rule](skills/apply-rule/SKILL.md)

## Test a rule from source

Run the focused test, then the package. The first two commands run without Z3. The last two require it.

```sh
./target/debug/siv test examples/python-layers/policy --rule arch.queries_in_db
./target/debug/siv test examples/python-layers/policy
./target/debug/siv --project examples/python-layers/policy check --strict
./target/debug/siv certify examples/python-layers/policy
```

The focused test accepts SQL in the database layer and rejects it in a service. Only a full package run can issue a certificate. In this checkout, `siv run` also uses Z3 to check whether the active rules can hold together within a bounded scope. See the [CLI guide](docs/reference/cli.md#test-a-rule-and-certify-its-package).

## Check SIV itself

Run `./target/debug/siv run` from the repository root with Python 3.11+ and Z3. The [workspace rules](siv/README.md) check that `siv-ir` stays independent of the engines, first-party extractors depend on the SDK and Cargo dependencies stay acyclic.

## Review changes to the verifier

A developer can fix the SQL call or relax the rule. The [governance example](examples/governance/README.md) compares those changes with adding an exception or recording a baseline.

In a source build with `siv govern`, `siv init` creates `siv/governance.siv`. Use `siv govern --against origin/main` to see which changes need approval, or `siv run --govern` to check code and policy together.

The default policy uses `behavioral` protection and allows eligible authors to approve their own changes. A rule edit can escape review if it affects only cases missing from the evidence. For independent review, use `protection strict`, set `allow_self_approval false` and give agents separate accounts outside the approver groups.

**Before requiring `siv/governance` in CI**

- A PR that changes native extractors, helpers, backends, dependencies or setup scripts can forge the unsigned report. Require code owner review for those paths, all workflows and the CODEOWNERS file.
- Require the expected GitHub App as the status source. GitHub Actions shares its identity across workflows. If untrusted writers can run workflows that publish statuses, restrict that permission or use a dedicated app for both pending and final updates and require that app instead.

Existing extractors must declare `dependencies` under `[extractor]`, even when the list is empty. See [ADR-014](docs/adr/014-verifier-governance.md) for migration and the optional GitHub Actions templates installed by `siv init --ci github`.

## Install SIV 0.1.1

Get the CLI and three extractors without compiling Rust. [Downloads, checksums and platform guides](https://github.com/matrujillo10/siv/releases/tag/v0.1.1).

**macOS · Apple Silicon** — Review the [Homebrew tap](https://github.com/matrujillo10/homebrew-tools) and stay online for the first launch.

```sh
brew install matrujillo10/tools/siv && siv --version
```

**Debian 12 · amd64** — Download the `.deb` and its matching `.sha256` from the release into an empty directory. Verify the digest against a trusted copy. Run these commands in that directory and review APT’s proposed changes.

```sh
sha256sum -c sivlang_0.1.1-1_amd64.deb.sha256 &&
  sudo apt install ./sivlang_0.1.1-1_amd64.deb &&
  /usr/bin/siv --version
```

Tested on Debian 12.15 under amd64 emulation. [Build from source](docs/tutorial.md#1-build-the-cli).

[SQL schemas](stdlib/examples/data/) · [Kubernetes](stdlib/examples/infra/) · [Transactions and S3](docs/tutorial.md) · [Architecture](docs/architecture.md) · [Apache 2.0](LICENSE)
