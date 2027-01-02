<img src="docs/assets/siv-logo.svg" width="100%" alt="SIV — System Invariant Verification">

<h1 align="center">Build better systems. <em>Faster.</em></h1>

<p align="center"><strong>Keep your AI agents aligned with your architecture.</strong></p>

An AI coding agent can bypass a module’s public API and still pass every test.
Turn your architectural decisions into rules you and your agents can check as you code, in Git hooks, and in CI.

**Check your system against your rules. Check your rules against each other.**

SIV is a verification engine. Its core is independent of your programming language, architecture, and domain. You define your own model in [`.siv`](docs/spec/siv-language.md) by describing what exists in your system, how the parts relate, and what must always hold.

[Extractors](sdk/python/README.md) turn code, schemas, and configuration into facts. A binder maps those facts to your model. SIV evaluates your rules against the mapped facts. In this source checkout, `siv run` also requires Z3 to check that the active rules can hold together within a bounded scope.

[Quickstart](https://sivlang.com/#quickstart) · [Field studies](https://sivlang.com/#field-studies) · [Install](#install-siv-011) · [Try the example](#try-it) · [Documentation](https://sivlang.com/docs/index.html) · [Releases](https://github.com/matrujillo10/siv/releases)

| What you model | Example invariant |
| --- | --- |
| [Service timeouts](examples/golden-set/packages/timeout-chain/rules/ordered.siv) | Timeouts must increase from worker to gateway to ingress. |
| [Module boundaries](examples/python-layers/policy/rules/module_imports.siv) | Services may import other services, but never another module’s database queries. |
| [Transactions](examples/no-io-in-tx/rules/no_io_in_tx.siv) | Paths from a transaction to external I/O must cross a post-commit or async boundary. |
| [Kubernetes](stdlib/rulesets/infra/rules/serving_workloads_have_readiness_probe.siv) | Every non-init container in a workload selected by a Service must declare a readiness probe. |
| [Tenant schemas](stdlib/rulesets/data/rules/tenant_column.siv) | Every tenant-scoped table must have a non-null tenant ID. |

**The same rule can span languages.** The module boundary rule checks [dependencies](examples/python-layers/policy/metamodel.siv) between modules. If you rewrite a Python service in Go, you can keep the rule unchanged by mapping equivalent facts from a Go extractor to the same model.

## What does SIV catch in a real project?

In a copy of TanStack Query, marking one package private made SIV flag **six unchanged manifests** that still required it. In a Python test suite, renaming one method kept the suite green while another test disappeared.

- [Try five rules on 49 open source projects](examples/field/survey/README.md). Run local fixtures or [replay real fixes](examples/field/survey/history.md). See how one change in Apache Dubbo cleared eight findings on four dependency cycles.
- [See a production setup with 210 active rules](examples/field/production/README.md). Follow a deadline across Python and deployment configuration in an 11,549-file monorepo. Inspect [time, memory and code size](examples/field/production/measurements.md), then run a Git hook and a clean CI check on a public photo gallery.

## One use case · Keeping SQL in the database layer

In this [Python application](examples/python-layers/), the users service needs a site ID to display a profile.
The team allows direct calls between services, but its [custom rule](examples/python-layers/policy/rules/queries_in_db.siv) reserves SQL for `db/` packages.

```siv
invariant {
  for query: Query
  assert query.layer == "db"
}
```

The [extractor](examples/python-layers/extractor/extract.py) finds `conn.execute()` on [line 5](examples/python-layers/app/users/service.py#L5). The [binder](examples/python-layers/siv/binder.siv) maps it to a `Query` with `layer = "service"`. SIV flags the call.

```diff
 from app.sites.service import site_name
+from app.users.db.queries import find_user


 def user_profile(conn, user_id):
-    row = conn.execute("SELECT site_id FROM users WHERE id = %s", (user_id,)).fetchone()
+    row = find_user(conn, user_id)
     return {"id": user_id, "site": site_name(conn, row[0])}
```

Calling `find_user()` clears the finding. All three remaining queries live in `db/`, and the import rule still passes.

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

## Try it

For the packaged 0.1.1 CLI, use the [compatible example snapshot](https://github.com/matrujillo10/siv/tree/00b169201fac10c0a8cfafe3546e4729f9a58c81/examples/python-layers).

To try this checkout, install Z3 and Python 3.10+ and review the [local extractor](examples/python-layers/extractor/extract.py).
From the repository root, build SIV and put it first on PATH. The Python tests also look up `siv` by name.
No database or app server required.

```sh
cargo build --locked -p siv-cli --target-dir target
export PATH="$PWD/target/debug:$PATH"
siv --project examples/python-layers run
```

**Exit 1 is expected.** The query rule flags `app/users/service.py:5`. Run the [example tests](examples/python-layers/test_example.py) to check both versions in a temporary copy.

```sh
python3 examples/python-layers/test_example.py
```

**Exit 0** means all expected outcomes matched. The extractor recognizes method names, so it can [miss custom wrappers](examples/python-layers/README.md#scope).

## Test a rule from source

With the CLI built from this checkout, try a focused test before running the
whole policy. The first two commands run without Z3. Install Z3 for the last two.

```sh
./target/debug/siv test examples/python-layers/policy --rule arch.queries_in_db
./target/debug/siv test examples/python-layers/policy
./target/debug/siv --project examples/python-layers/policy check --strict
./target/debug/siv certify examples/python-layers/policy
```

The focused test checks two authored examples. It passes when the rule
accepts SQL in the database layer and rejects SQL in the service layer.
Only a whole-package certification can grant custom backend tiers.
See the [CLI migration guide](docs/reference/cli.md#test-a-rule-and-certify-its-package).

## Check SIV itself

The [workspace policy](siv/README.md) checks that `siv-ir` stays independent
of the engines, first-party extractors depend on the SDK, and Cargo dependencies stay acyclic.
Run `./target/debug/siv run` from a source build with Python 3.11+ and Z3.

## Keep improvements after adopting a rule

A function with a frozen complexity ceiling of 15 improves to 12. Can a later change raise it to 13? The [Python complexity example](examples/field/python-complexity/README.md) combines an ordinary limit with a temporal rule. The first rule accepts the old debt. The second catches the regression against the pull request base, including in a staged checkout.

## Use SIV in your project

Start with [Discover rules](skills/discover-rules/SKILL.md) to find one to three decisions your team already enforces. The guide links the [extractor](skills/create-extractor/SKILL.md), [rule](skills/create-rule/SKILL.md) and [adoption](skills/apply-rule/SKILL.md) workflows. Test a small change that should fail before adding the rule to CI.

Run `siv doctor` to identify starter rules and extractors. Once configured, use `siv run` while you code or ask your agent to run it after each change.

Use [`siv run --staged`](docs/reference/cli.md#comparing-source-snapshots) in a Git pre-commit hook to check the index. A fix you have yet to stage can hide a regression in an ordinary working-tree run. Use `siv run` on a clean CI checkout. For temporal rules, choose the same comparison base in both places and make sure CI fetches it.

Check the reported counts against the subjects you expect. A [baseline](docs/reference/baselines.md) lets you block new violations while fixing existing ones.

### Check a real project

[Run SIV against chi, HttpRouter, Express, Starlette or Flask](examples/field/README.md). Each walkthrough tests a pinned snapshot and plants violations in a disposable copy. The Go API example confirms a callback signature break with the Go compiler. The temporal Python example catches a staged API regression even when the working tree contains a fix. Start with the local fixtures to explore the rules without cloning an application.

### Review changes to the verifier

With a source build that includes `siv govern`, `siv init` creates `siv/governance.siv`. Use `siv govern --against origin/main` in a Git checkout to see which changes need approval, or `siv run --govern` to check your code and verifier together.

Try the [governance example](examples/governance/README.md) to compare fixing the SQL call, relaxing the rule, adding an exception and recording a baseline.

The default policy uses `behavioral` protection and allows eligible authors to approve their own changes. A rule edit can escape review if it affects only cases missing from the evidence. For independent review, use `protection strict`, set `allow_self_approval false` and give agents separate accounts outside the approver groups.

**Before requiring `siv/governance` in CI**

- A PR that changes native extractors, helpers, backends, dependencies or setup scripts can forge the unsigned report. Require code owner review for those paths, all workflows and the CODEOWNERS file.
- Require the expected GitHub App as the status source. GitHub Actions shares its identity across workflows. If untrusted writers can run workflows that publish statuses, restrict that permission or use a dedicated app for both pending and final updates and require that app instead.

Existing extractors must declare `dependencies` under `[extractor]`, even when the list is empty. See [ADR-014](docs/adr/014-verifier-governance.md) for migration and the optional GitHub Actions templates installed by `siv init --ci github`.

[SQL schemas](stdlib/examples/data/) · [Kubernetes](stdlib/examples/infra/) · [Transactions and S3](docs/tutorial.md) · [Architecture](docs/architecture.md) · [Apache 2.0](LICENSE)
