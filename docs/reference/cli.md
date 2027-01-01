# CLI reference

Run SIV at the project root or use `siv --project <path>` before a subcommand. Use `siv <command> --help` for its accepted flags.

## Identify your build

This page follows the source revision you are reading. Run `siv --version`, `siv --help` and `siv run --help` **on the executable your job calls**. Compare the options with the [generated command index](#generated-command-index). The published [0.1.1 package](https://github.com/matrujillo10/siv/releases/tag/v0.1.1) and development builds can share a version number.

| Probe | Packaged v0.1.1 | This checkout |
|---|---|---|
| `siv --version` | `siv 0.1.1` | Includes build identity |
| Installed command inventory | Use `siv --help` | `siv reference --format json` |
| Project governance | Absent | `siv govern` |
| Coverage flag | `--strict-coverage` | Required targets and graph integrity checked automatically |
| Refresh and store | `siv run --no-cache` | `siv run --invalidate-cache` |

Use the bundled examples with a packaged binary. For this guide, build from the same checkout with `cargo build --locked -p siv-cli --target-dir target` and invoke `./target/debug/siv`. Use a separate target directory per Git worktree. A shared directory can retain another checkout’s binary. Compare `./target/debug/siv --version` with `git rev-parse HEAD` before comparing builds. Rebuild companions and update copied SDK files together. Maintainers can regenerate the index with `python3 .github/scripts/cli_reference.py target/debug/siv`.

### Inspect the installed CLI

Run `siv reference` from any directory to list commands, usage and options.
The command reads the installed argument parser without loading a project,
starting Z3 or invoking an extractor. For automation, use
`siv reference --format json`. The response has its own `schema_version` (1),
`build.version`, an optional `build.revision` and a flat `commands` list.

Select a command by its full `path`, such as `siv baseline freeze`. Each entry
includes `usage`, `about` and `arguments`. Match a long option by `long`, such as
`--allow-grow`. Match positional arguments by their one-based `position` in the
command. For example, the package in `siv test` has `position: 1` and no long
or short flag. Options have `position: null`. The root
entry `siv` lists inherited options once with `global: true`. Use `syntax` and `help` for display.
`defaults` and `choices` contain values declared by the parser. An empty list
does not rule out runtime defaults or additional validation. For example,
`--format` is global but SARIF is only available for a run.

CI checks the [generated index](#generated-command-index) against this JSON.
When the installed release lacks `reference`, inspect its own `--help` output
and use the corresponding release documentation.

## From a package to an active rule

1. The package's `siv.ruleset.toml` lists the metamodel and rule files. Declare the dependency in `siv/deps.toml`. Enable the individual rules with `use` in `siv/ruleset.siv`. Check the expected rule names in the run report. A package test can succeed before any consumer enables that rule.
2. Each producer needs a [schema and runtime configuration](extractor-contract.md). Use `per_target` for analysis across files in one target and `per_file` only for independent files. Declare application environment inputs with `pass_env` in that extractor's `siv/runtime.toml` entry. Inspect `cache_env` with `siv --format json run --profile`. Keep executable lookup and host dependencies stable too.
3. Inspect `siv --format json binder --resolved`. Qualify ambiguous raw selectors with their producer alias, e.g. `api.raw.Node`. For two classifications of the same selection, use one binding with multiple targets like `as DataModel.DataRecord, StorageAsset.StoredFile`. Use separate named bindings for distinct filters. A `bind relation` has no `where` clause. Bind its endpoints and scope the rule to a subset, or emit a distinct relation when the producer knows which edges qualify.
4. Run `siv check --strict` with Z3 to check the logical model. Run `siv run` to evaluate facts and require consistency at the project scope. Install Z3 on your `PATH` or set `[solver].binary` in `siv/runtime.toml`. Remove the old `--l1` flag from run scripts. The redundancy sweep remains separate. If Z3 answers `unknown` on a consistency probe, analysis fails. An `unknown` answer on a redundancy probe produces a warning that `check --strict` treats as a failure. Run `siv certify` against the package for fixture-based certification.

### Choosing an exception selector

The analysis report counts statically checked declarations in `exceptions_checked`, including fingerprints. Exceptions never change the solver verdict. An exception targeting a disabled rule yields `inactive_exception`, a warning that blocks under `--strict`. Ordinary runs mark its `exception_usage` entry with `inactive: true` and continue. Active rules with incomplete evaluation still report undetermined usage.

**Migration.** The solver no longer reports `dead_exception` for impossible guards. Inspect `stale_exceptions` after evaluating relevant subjects and use `undetermined_exception_rules` to identify incomplete evaluations. A permanent policy boundary belongs in the rule or binding. See the [Golden Set example](../tutorial.md#explore-the-golden-set).


In the Golden Set, the permanent retention policy belongs in the `PurgeEligible` binding. It selects expired invoices. For a temporary deviation, see `legacy_archive` in the language specification. That exception names the `invoice_pdfs` binding and uses `when path == "invoices/legacy.pdf"` to excuse one missing purge during a migration. Use the binding label or repeat the exact source and `where` filter. The `when` condition narrows the exception within that binding.

For a single known finding, use a named exception with the full fingerprint from the report. The illustrative form is `except name on rule.id fingerprint "sha256:…" because "reason"`. Copy all 64 hex digits. This matches a finding's identity, so a change to a measurement outside that identity can leave the exception in effect.

## 1. Command surface

| Command | Purpose |
|---|---|
| `siv reference` | List installed commands, flags and usage without loading a project. |
| `siv init` | Create the initial project configuration. |
| `siv doctor` | Inspect the local environment and extractor availability. |
| `siv run` | Check composed consistency with Z3, evaluate configured rules against extracted facts and print a Guarantee Report. |
| `siv run --jobs 1` | Run extractors and Z3 serially. The automatic limit is the available CPU parallelism capped at two. |
| `siv run --explain` | Trace quantified failures to matching entities and their compared values. |
| `siv run --profile` | Include timings, scope reuse and fact counts in the Guarantee Report. |
| `siv run --no-cache` | Re-extract without reading or storing automatic results. |
| `siv run --invalidate-cache` | Clear automatic facts, verification evidence and cached L1 success after preflight, then repopulate them. |
| `siv ingest <file-or-dash> [--extractor <id>] [--scope <key>]` | Validate Fact IR JSONL against the declared manual producer schema and replace one manual scope. |
| `siv facts --stats` | Inspect combined automatic and manual facts. |
| `siv cache clear [--extractor <name>]` | Clear automatic facts, verification evidence and L1 success. A named extractor clears only its facts. Manual input survives. |
| `siv binder --resolved` | Inspect the effective binder and its raw producers. JSON `binding_sources.entities` and `binding_sources.relations` map each flattened selector to its producer alias, extractor ID, manual flag and canonical name. Use the alias field directly, since aliases can contain punctuation. |
| `siv emit-rules --check` | Check whether the generated rule documentation is current. |
| `siv check --strict` | Check rule consistency with Z3 and treat warnings as blocking. |
| `siv test [PACKAGE] [--rule NAME]` | Run author examples or extractor fixtures. A fully qualified rule name selects a single rule in a ruleset. |
| `siv test --integration` | Exercise consumer source fixtures against the project’s extractors, binder and active rules. |
| `siv certify [PACKAGE]` | Certify an entire ruleset or extractor package. |

### Migrating verification scripts

This source build requires Z3 for `siv run`, `siv run --govern`, `siv govern evaluate`, `siv baseline freeze` and `siv baseline prune`. Install it on the local and CI paths or set `[solver].binary` in `siv/runtime.toml`. Remove the former `--l1` flag from `siv run`. Passing it now returns usage error 2. Existing protected workflows may still pass `--l1` to `siv govern evaluate`. It has no effect because consistency is mandatory. A logical contradiction blocks verification even if no current facts match the conflicting rules.

The human report marks reused L1 evidence with `(cached)`. JSON exposes `l1.cache_hit` and SARIF exposes `runs[0].properties.siv.l1.cacheHit`. They are available without `--profile`. To require a fresh solver pass, run `siv run --no-cache` and check that L1 passed with the flag false.

### Check whether one scenario can exist

Use `siv check --can-exist FILE` to ask whether the active declarative rules
admit a model containing the scenario's facts. Z3 may add more facts within
the selected scope. For example, from this checkout with Z3 available, run

```bash
pkg=examples/golden-set/packages/timeout-chain
siv --project "$pkg" check --scope 4 --can-exist "$pkg/l2/scenarios/valid_timeouts.siv"
```

This returns 0 for a possible scenario. Using `inverted_timeouts.siv` returns
1 and identifies the blocking rule. The file must contain exactly one
`scenario`. Zero or multiple scenarios return 3. The probe ignores the
expected outcome and replaces the consistency and redundancy sweep.
Run `siv check --strict` separately for that analysis. Use `siv test "$pkg"`
to evaluate all shared scenarios against their expected outcomes.

### Test a rule and certify its package

Use a source build from this checkout. Migrate scripts from `siv verify` to
`siv check` and from `siv test-l2` to `siv certify`. Both old spellings are
retired. `check` analyzes the rules themselves. Use `run` to evaluate a
project’s facts and `test` for quick feedback without changing certificates.
The human summary of `check` now labels the exception count `exceptions_checked=`.
Use `--format json` for automation.
From the repository root, run the following commands with Z3 installed.

```bash
siv test examples/python-layers/policy --rule arch.queries_in_db
siv test examples/python-layers/policy
siv certify examples/python-layers/policy
```

The first command checks two scenarios. One allows SQL in the database
layer and one rejects SQL in a service. The second also checks the import
rule, including a third scenario for a cross-module import. The last command
runs the full suite, package consistency, redundancy and internal SMT/SQL checks.
An opaque-only ruleset needs author examples and an executable backend.
It skips the declarative solver. Extractor packages run fixture, schema,
coverage and determinism checks with either command.

In a certification report, `positive_worlds_coverage_kind` describes what
the SQL oracle counted. The field appears when at least one positive Z3
world was confirmed. `positive_worlds_exercising_guard` counts worlds with
at least one applicable subject or witness. For a `global` aggregate there
is no subject count and this field stays zero.

A finding's `docs` value is the author's reference. Resolve relative paths
from the rule package directory containing `siv.ruleset.toml`. For example,
a rule in `policy/` with `docs "./docs/fix.md"` points to `policy/docs/fix.md`.
The JSON report preserves the reference as written. For relative files, the
human report names the ruleset and JSON adds `docs_package`. Look up that
key under `[rulesets]` in `siv/deps.toml` to find the package. The key stays
valid when a dependency comes from the cache or a staged checkout. SARIF
includes the same key in the rule's `properties.docsPackage` and help text.
Only HTTP(S) links with a host qualify for `helpUri`. The certifier and runner
both exclude URIs, absolute paths and network paths from package lookup.

**Upgrading a custom backend.** Run `siv certify` on the ruleset again
after upgrading to the new command fingerprints. All formal backends
and programmatic backends with an explicit `.pyc` entry change keys.
An earlier certificate stays on disk under the old key. Until you
recertify, `siv run` reports `uncertified` and skips reuse of the old
opaque result.

- `test` does not run Z3 or issue, revoke or refresh certificates. Its JSON
  uses `passed`. A ruleset test with no applicable scenarios fails.
  Inspect `missing_expectations`, `opaque_without_backend` and `backends`
  for failure details. Each backend reports scenario counts, technical
  errors, structured discrepancies and its own `passed` flag. Extractor
  tests report `fixtures`, `selected_files`, schema and coverage results.
  Test results never claim a certification tier or an artifact key.
- `--rule` typechecks the whole package, executes only the selected rule
  and runs shared cases that name it or say `expect pass`.
- Write ruleset cases in `l2/scenarios/*.siv`. Name every expected failure,
  e.g. `expect { arch.controller_imports: fail }`. Move all cases out of
  `l2/positive/`, `l2/negative/` and `l2/mutants/`. Keep each regression,
  including mutants. Replace bare `expect fail` with the named failures and
  remove the retired directories before testing or
  certifying. See the [scenario syntax](../spec/siv-language.md).
- `certify` accepts no rule selector. Its JSON uses `certified`.
  The consumer selected by `--project` supplies solver scope and per-query
  timeout, and stores opaque backend artifacts under `.siv/cache/l2/`.
  Previous certificate formats are invalid. Changing an expectation
  invalidates the previous tier. Re-run certification
  in each consumer that needs it.
- The positional path selects the package. If omitted, both commands use
  the project root. Neither command evaluates the consumer's source files.

Use the [baseline commands](baselines.md) to track known violations separately from new ones.

### Test a project from source files

Run `siv --project examples/python-layers test --integration` with a source build.
Each `siv/integration/*.toml` describes a separate source tree. For example,
the [inline query fixture](../../examples/python-layers/siv/integration/inline-query.toml)
makes the same call in two places and expects only the service call to violate the rule.

- `[files]` maps project-relative paths to inline UTF-8 text or the bytes of a
  sibling fixture file. For example, `"app/index.scip" = { from = "shop.bin" }`
  reads `siv/integration/shop.bin`. Use forward slashes in destination paths.
  The `from` name must be a single regular file beside the TOML document.
  Directories and symlinks are rejected. Pick a suffix excluded by your real
  extraction patterns to keep test data out of production facts.
- When the project configures a temporal extractor, include `[previous_files]`
  in every case. It uses the same format as `[files]`. Both tables must be
  explicit. For an addition leave `[previous_files]` empty. For a deletion
  leave `[files]` empty. A temporal target can select files on either side.
  Ordinary extractors read only `[files]`. Projects without temporal extractors
  reject `[previous_files]`. No Git history or comparison revision is needed.
  Run `siv --project examples/field/python-api test --integration` to try a
  [new required keyword](../../examples/field/python-api/siv/integration/required-keyword.toml)
  and a [deleted module](../../examples/field/python-api/siv/integration/deleted-module.toml).
- Include inputs for all required targets. Adding a target requires updating
  cases that omit it. The same binary fixture can serve multiple cases.
  This catches mistakes in the complete configuration, including a missing
  second target when the first one still selects files. Every case needs
  at least one selected file. Use `siv test PACKAGE` for isolated unit tests.
- `[expect]` maps fully qualified rule names to `"pass"`, `"fail"` or
  `{ fail = [["source-id", "destination-id"]] }`. The last form checks the exact
  set of violating tuples. ID order follows the rule's `for` variables. A global
  finding has an empty tuple. A backend with a single ID uses a one-element tuple.
- Name at least one active rule. An unexpected violation of any other rule
  also fails the case. Test a known violation alongside a compliant example
  to detect filters that accidentally remove all subjects.
- Each case runs in a fresh directory and Fact Store. It uses the project’s
  real extractor configuration and trust checks, bindings and rule parameters.
  No manual facts, baseline entries or project waivers apply to these fixtures.
  Review extractor code before execution. A temporary directory isolates inputs
  and provides no OS sandbox.
- `--format json` reports cases in file-name order. Each case lists `errors`
  with the phase, underlying exit code, message and extractor diagnostics,
  including `timeout_key` when available. Each item in `mismatches` names the
  rule, expected and observed statuses, and the `missing` and `unexpected`
  subject tuples. A mismatch exits 1. Invalid
  input, a missing suite, an inactive rule expectation or an inconclusive check
  exits 3 even if a different case mismatches. No certificates change.

## 2. Output formats (`--format`)

- `human` is the default. Each finding includes a rule name, a reason and the source location when available.
- `json` provides structured results for automation. Inspect coverage and blind spots alongside verdicts.
- `sarif` exports SARIF 2.1.0 from `siv run`. Add `--include-baselined` to include known violations as suppressed results.

### Reading a JSON run

Run JSON now uses schema version 3. Check `status` before reading the report. Both outcomes include `schema_version`, `exit_code` and `build.version`. A source checkout also supplies `build.revision` when Git can resolve HEAD at build time. Use `siv --version` to inspect the binary.

- `completed` means SIV produced a report. Check `exit_code` and `verdicts` for violations, missing evidence and technical errors.
- `aborted` means the pipeline stopped before producing a report. Read `phase` and `diagnostics[]`. Each entry includes a message and the extractor alias when available. The top-level `message` remains available. There are no verdicts.

For `run --govern`, the outer `status` remains the governance decision. The candidate run is under `validation`. If governance fails before it can produce an evaluation, the outer status is `ERROR` and the run abort is under `validation`. A missing comparison revision produces `INCONCLUSIVE` and exit 2. A candidate extractor crash preserves the extractor alias, phase and exit 3. An aborted candidate has no verdict, so the governance field `validation_exit_code` stays null. The live run reports the error under `validation.exit_code` and in its combined exit code. Saved governance evaluation files keep their own schema and authorization policy.

### Evidence for global findings

For a failed global comparison such as `assert sum(i.cost for i: Item) <= 40`, the message includes the observed values. The JSON finding includes `evidence.comparison` with `left`, `operator`, `right` and `expected`. The expected truth value is false for a forbidden comparison. SQL returns both integer values from the same evaluation. Compound conditions do not trigger extra queries to obtain missing operands.

For a failed top-level `acyclic` assertion, `evidence.cycles[]` contains the relation and a complete closed list of node IDs, even when the displayed cycle is abbreviated. The first witness node with a path and a positive line supplies `source_file` and `line` on the finding itself. Human output, SARIF and baseline hints reuse this location, which may change across runs. If no node qualifies, the finding stays unlocated and SARIF keeps a logical location. Global identity stays `__system__` with an empty tuple. Measurements, paths and witness IDs are excluded from the violation fingerprint.

### Explaining quantifier witnesses

`--explain` can reuse previously collected witnesses, including partial evidence from overflow or the collection limit. Partial results retain their warning and are recomputed if an exception or baseline changes which findings receive priority. A missing explanation or a previous query failure requires rebuilding the temporary projection and rerunning only the affected rules. The cache stores witnesses separately from ordinary decisions. A plain run skips the witness payload, even when it refreshes another rule. `--invalidate-cache` clears both. A missing or damaged witness payload leaves the ordinary decisions usable.

Use `siv --format json run --explain` to investigate a violation without rewriting the rule. For example, a rule that forbids an operation when a matching call exists reports one violation for that operation. The finding's `evidence.quantifiers[]` lists each matching call under `matches`, ordered by entity ID. A universal assertion reports counterexamples. If a required witness is absent, the match list is empty.

- Each entry names the quantifier, the variable and its canonical entity type. An `acyclic` assertion has no variable in the rule text, so its `variable` label shows the relation, for example `acyclic(Graph.Node.calls)`. Its matches are the nodes that belong to cycles. Matches carry `entity_id`, any compared attribute `values` and any `nested` evidence for that match. A presence test alone never includes the value. Treat the output as project data.
- Human and SARIF messages show up to 12 matches per finding across all nested quantifiers and include counts for omitted matches. Use `--format json` for all collected evidence. Each rule can collect up to 16,384 matches across all findings and nested quantifiers. Blocking findings receive this budget before exempted or baselined findings. Check `evidence.incomplete` before interpreting a list as exhaustive. Reaching the limit preserves all violations and the exit code. With `--govern` this detail applies to the candidate report. The approval inputs stay the same.
- Ordinary queries can stop at the first decisive witness. Expanding a finding can cost more time and memory, especially for nested quantifiers. A decisive witness still counts when another candidate overflows. Read `evidence.incomplete` for the reason and treat the listed matches as partial. An overflow that prevents the original decision remains an error with either command.

This explains quantifiers in the logical condition of a failed declarative rule. It does not enumerate aggregate inputs or paths through `reaches`. Finding tuples, counts, exception matches, baseline fingerprints and exit status stay the same.

### Exception usage

SIV checks each exception against raw violations. Suppose a predicate covers A and B, and a fingerprint also covers A. The predicate matches two violations, the fingerprint matches one and the total is two. A second backend reporting the same fingerprint leaves the counts unchanged.

- `exception_usage[]` identifies each declaration by `rule`, `name`, `kind`, `source_file` and `line`. A disabled rule has `inactive: true`. Read `matched_violations` as a partial count when `conclusive` is false. An unmatched exception on an inconclusive rule cannot establish staleness.
- `exempted_violations` counts distinct fingerprints. `exempted_findings[]` preserves individual backend findings and lists every matching exception.
- `stale_exceptions[]` blocks the run. A predicate needs a nonempty raw domain for SIV to call it stale. For example, a rule over delete operations may finish conclusively with zero operations. A retention predicate then shows `conclusive: true` and `matched_violations: 0` without appearing in `stale_exceptions`. A fingerprint can be checked even on an empty domain.

For a predicate, `where` identifies an existing filtered binding. Its expression must match the binding filter exactly. Use the binding label instead to avoid repeating that expression. A `when` guard further restricts the bound subject and can cover future violations. Use a [fingerprint](baselines.md) to accept only a specific rule and ordered tuple of IDs. A new measurement or line number for that same tuple keeps the fingerprint.

## 3. Semantic exit codes

| Exit | Meaning | Next step |
|---|---|---|
| 0 | No blocking failure | Check coverage and any baselined findings. |
| 1 | Violation, stale exception, stale baseline or consistency conflict | Inspect the reported rule and affected entities. |
| 2 | Missing evidence, unclassified entities under a blocking policy or invalid command usage | Read the diagnostic and check inputs and arguments. |
| 3 | Technical error | Inspect syntax, extractor failures, timeouts and solver availability. |

SIV checks global satisfiability across all active declarative rules. Baseline eligibility leaves type and bound-class occupancy and unguarded tuple checks unchanged. When a rule that allows baselines blocks another rule’s explicit `when` guard, SIV rechecks the guard without that premise. The rule being checked keeps its own obligation. A contradiction still blocks the run. When deciding whether other rules imply a rule, SIV excludes rules that allow baselines from the premises. See [baseline permissions](../spec/siv-language.md#permission-to-record-existing-violations).

An inconclusive redundancy check warns by default. In `check --strict` it is a technical error (exit 3). A proven redundancy alone blocks strict verification with exit 1. An inconclusive consistency check always returns 3.

When combining validation and governance, technical errors take precedence over violations, then missing evidence, then success. The combined `exit_code` can differ from the individual `validation.exit_code`. Closing a report pipe early preserves the computed exit code.

`siv baseline check --against <ref>` compares the working-tree baselines with the exact revision. It returns `1` for a new file, a new entry or a retained entry whose measurement field changed. Editing a frozen value under the same field returns `3`. See the [baseline comparison examples](baselines.md).

## Extraction failures

SIV checks all active extractors before opening the cache. Any failed preflight blocks all launches. During extraction, a failed producer leaves the others free to finish unless the shared store fails. A successful producer can refresh its own cached rows. SIV aborts before binding or evaluating rules if any producer fails. It cannot use a failed producer’s old facts to supply a verdict.

Both the human report and the JSON `diagnostics` array list the failures in alias order. A timed-out extractor includes `timeout_key`, for example `extractors.billing.timeout_ms` in `siv/runtime.toml`. Check that extractor's input and runtime budget. The solver has its own timeout.

## Verdicts and coverage

**Migration.** Remove `--strict-coverage` from local hooks, CI and governance jobs. Required target selection and endpoint integrity are enforced on every run. If a nonempty population is a project requirement, state it in a rule or check your expected domain in a fixture. Test a known violation to catch an empty filter or extractor regression. The solver’s `check --strict` and governance’s strict protection level are independent settings.

Each configured target must select at least one file. If a required target selects zero, SIV aborts preflight (exit 3) before opening the cache or running extractors. Check the pattern base first. A pattern containing `/` is relative to the project root for `per_file` and the target for `per_target`.

If a directory may intentionally contain no matching files, mark that target optional in `siv/runtime.toml`.

```toml
[extractors.sql]
targets = ["db", { path = "pending", optional = true }]
```

Both paths must exist and stay inside the project. In this example, `db` must have matching files. The human report and JSON `extractors[].targets[]` show the configured `path`, `optional` flag and `matched_files` count. These counts precede cache lookup and deduplication. Two overlapping per-file targets can count the same file. A fully cached run still reports every match.

Rules evaluate the resulting model. In JSON, each verdict and each entry in its `backends` list carries a `coverage_kind` describing its own `entities_evaluated` field.

| Kind | Meaning |
|---|---|
| `entities` | Subjects in a single-variable domain or an entity count supplied by a backend. |
| `tuples` | Ordered combinations of subjects for a multi-variable domain. |
| `witnesses` or `witness_tuples` | Matches of a leading existential quantifier or sequence of existential quantifiers. |
| `global` | The expression has no enumerable outer domain. A subject count is inapplicable (`null`). |
| `unknown` | No measurement is available. |

For a declarative `for` rule, the entity or tuple count covers subjects that pass `when` and remain outside predicate exception scopes. The CLI labels this count `after predicate exceptions` when such a scope is configured. A count of zero can coexist with exempted violations. For example, if a single record violates a rule and a predicate exempts that record, the report shows `0 entities after predicate exceptions` and lists the exempted finding. A fingerprint exception for the same finding leaves the count at one. Check `exception_usage` and `exempted_findings` alongside the count. Their totals cannot reconstruct the original population because scopes can overlap and include compliant subjects.

Files can match even if a rule has no applicable subjects. The rule's formula determines its ordinary verdict. For example, a prohibition can pass on an empty domain, while a requirement that at least one subject exist will fail. Counts do not override the result. A global formula can have no applicable count. Missing evidence still blocks an active opaque rule without a backend.

### Migrating relation bindings

SIV validates references after assembling facts across files, scopes and extractors. Every emitted relation needs a source and at least one destination. Every ID must resolve, including references in relations the project does not use. Model relations also check the type of each endpoint against its entity bindings, including any inherited memberships.

For example, to retain calls from public to private functions, bind all functions to a broad type and select public functions separately. This illustrative binder assumes a `PublicFunction` subset and a `Function.calls(Function)` relation.

```siv
binder app {
  bind functions: raw.Function as Code.Function
  bind public_functions: raw.Function where visible == true as Code.PublicFunction
  bind relation raw.Function.calls as Code.Function.calls
}
```

A rule can now quantify over public functions while following calls through the entire graph. If a relationship instead requires two public functions, a private destination aborts binding. An override that removes a required endpoint has the same effect. Add the missing entity binding, narrow the emitted edge set, or broaden the relationship's declared types to match the intended model. Emit typed external entities when a producer can identify them. For distinct connection kinds, use separate relation names. Model a connection with attributes as an entity linked to its participants.

A binding failure exits with code 3 before any verdict. The diagnostic groups failures by relation and reason, with counts and up to five examples each. A cross-file reference is valid when the other file supplies the endpoint. If no connection exists, omit the fact instead of emitting an empty destination list.

## Profiling an ordinary run

```sh
siv run --profile
siv --format json run --profile
```

Compare a cold run, a second run in the same worktree and a run after one edit. Use a release binary. Measure CLI startup and output separately when budgeting hook latency.

The `--jobs N` limit (a positive integer) covers extraction and L1 together.
In ordinary projects, full batches use the entire limit for extraction. On a consistency
cache miss, Z3 can use a spare slot in the last batch. With three extractors
and two jobs, the first two extractors can run together, then the third
can run alongside Z3. With two extractors and two jobs, the solver runs
after extraction.
Temporal producers write two stores and execute serially within a batch.
Consecutive ordinary producers in a mixed project remain eligible for parallel execution.
With one job extraction and L1 never overlap. The solver only reads the
logical model. If extraction fails, SIV waits for the solver to finish,
reports the extraction error and discards any new solver result.
SIV joins each batch before parsing outputs and committing each producer atomically
in alias order. A failed producer blocks verification. Other successful producers can
still refresh their caches. A shared storage error stops subsequent writes and batches.
Projects migrating from serial extraction should pass `--jobs 1` to
`siv run`, `siv baseline freeze` and `siv baseline prune` when an extractor
needs exclusive access to a resource or high peak memory. All three commands
have the same default and accept the same override. Library callers can set
`RunOptions.jobs`. Baseline migration and comparison do not run extractors.
The limit controls concurrent jobs. It does not cap total memory or threads inside
an extractor. Governance evaluation stays serial and `--jobs` conflicts with `--govern`.
Individual extractor timings can overlap, so use the extraction stage for wall time.

The default output stays unchanged. With `--profile`, the human report lists all extractors and the ten slowest rules. JSON adds an optional `profile` object to the existing report, including all rules. Timings use a monotonic clock and appear as decimal milliseconds in JSON. They have no effect on the verdict or exit code. The flag is unavailable with governance or SARIF.

| Field | Interpretation |
|---|---|
| `total_ms` | Runner wall time from loading the project through report construction, excluding CLI startup, formatting and printing. |
| `stages` | Project loading, discovery, hashing, store opening and validation, model merge, extraction, binding, evaluation, reporting and L1 consistency. Hashing includes extractor fingerprints and resolving physical input paths. |
| `extractors[]` | Name, elapsed time including discovery and hashing, matched files, cached, extracted and removed scopes, current entity and relation counts, and counts written this run. Totals can include manual scopes sharing the package name. |
| `extractors[].cache_env` | Environment inputs to the cache key, sorted by name. A present name maps to `true` even when its value is empty. An unset name requested in `pass_env` maps to `false`. Values are never included in this field. See [environment inputs](extractor-contract.md#environment-inputs). |
| `extractors[].git_fingerprints` | Legacy counter, always zero. SIV hashes worktree bytes for every matched file. |
| `hit_rate` | Hits divided by hits plus extracted scopes, or `null` for no active scopes. A directory can cover many files with one scope. |
| `rules[]` | Name, elapsed time, reported subject count (possibly unknown), findings after exemptions and baselines, and timings for each backend that ran. Backend times are included in rule time. |
| `binding_ms` | Reads of raw entities and relations, creation of empty tables and indexes, entity projection, relation resolution and writes, attribute writes and validation, and commit. The initial DDL is in `schema_and_indexes`. Building both relation indexes after inserting the edges is included in `write_relations`. |
| `rules[].sql_ms` | SQL generation, graph preparation, fetching violations (including decoding findings), coverage, and any exception-domain or witness work. Missing phases did not run. |
| `l1_overlap_ms` | Wall time counted in both extraction and L1 when concurrent. Subtract it once from their sum to get the combined time. |
| `projection_skipped` | All required evidence was reusable, so the runner skipped reconstruction of the model. |
| `rules[].cache_hit` | The runner reused raw results for every backend of this rule and applied current project policy. A cached query has no SQL timings. |
| `rules[].cache_reason` | Why raw verification evidence was reused or evaluated again. The human profile shows this for the ten slowest rules. |
| `binding_ms.fact_fingerprints` | Time spent checking the current verification inputs, including hashing raw facts and looking up prior evidence. |
| `l1_cache_hit` | True when the last complete consistency success applies to this run. |
| `solver_queries[]` | On a miss, each incremental probe from pushing its frame through the satisfiability reply. Includes kind, subject and result. Encoding, startup, unsat-core retrieval and teardown contribute to the overall L1 stage. The human report lists the ten slowest probes. |

Look up `cache_reason` in the JSON profile for each rule. A rule with several backends reports one reason for a miss, even if some backends had hits. Check each verdict's `backends[].cache_hit` for the individual results.

| Reason | Meaning |
|---|---|
| `reused` | All required raw evidence was reusable. |
| `disabled` | This invocation bypasses verification reuse, for example with `--no-cache`. |
| `invalidated` | `--invalidate-cache` cleared the previous evidence. |
| `no_valid_entry` | No valid entry matched. This covers a cold cache, damaged records and opaque backend identity changes. |
| `key_changed` | A previous declarative rule entry had a different key. SIV cannot tell which input changed from the digest alone. |
| `explanation_unavailable` | The verdict matched but its saved witnesses could not satisfy `--explain`. |
| `backend_not_cacheable` | An opaque backend requires fresh execution by default. |
| `unavailable` | SIV could not establish safe reuse, for example when a backend argument has no file identity. |
| `projection_invalid` | A data-quality error during projection discarded otherwise reusable evidence. The rule ran again. |
| `not_evaluated` | No backend ran or supplied evidence for this rule. This includes rules directly blocked by a data-quality error. |

On an unchanged project, `siv run` can skip binding and evaluation even if it had to extract a file whose facts stayed identical. Switching from `--project sample` to the absolute path of the same project keeps the binder’s cache key. Reformatting a binding also preserves its key when the resolved filters, exclusions, targets, order and policies stay the same. Changing the file path or line number **of a fact** invalidates its evidence so findings point to the current source. A fact change rebuilds and validates the model. If only one rule reads the affected types or relations, other rules can still reuse their evidence. The runner follows subset ancestors and chains of relationship bindings. It checks all inputs when it cannot separate producers or a typed exception adds dependencies. A changed rule parameter triggers fresh evaluation of that rule. Project exceptions and baselines are always applied to the current evidence. A change to a typed exception guard can require a new query. Opaque backends run each time by default. Protected governance evaluation uses a separate store.

A pure opaque backend can opt into reuse with `cacheable = true` in its `backend.toml`. This promises deterministic results, no required side effects and no undeclared inputs. Keep the default for tools that rely on the clock, services, installed libraries that can change independently, or files outside the backend package and explicit file arguments. SIV rechecks the package, executable, invocation, environment, projected inputs and current certification tier before reuse. If it cannot establish that identity, the backend runs.

Ordinary human output marks cached results. JSON includes `projection_skipped` and `verdicts[].backends[].cache_hit`, even without `--profile`. In SARIF look for `projectionSkipped` and `cachedBackends` in `runs[].properties.siv`. A reused failure can still be blocked or exempted by current policy.

Use `--no-cache` to compare a fresh report without writing to the automatic cache. Use `--invalidate-cache` to clear and repopulate it. Combining both clears it and leaves it empty. Manual inputs survive all four combinations.

These breakdowns are included in the corresponding stage and backend durations. Adding them to `stages` would count work twice. Teardown and instrumentation can leave a remainder. Query times reflect the order in which the engine executed them, including any first-use costs.

A failing run that produces a Guarantee Report includes timings for completed work. A fatal error before report construction retains the ordinary error response. Profiling reuses extraction and coverage counters and does not persist measurements.

To benchmark end-to-end CLI latency in a temporary Git worktree, run the following from the repository root. The benchmark checks report equivalence and prints median and p95 latency for warm runs, one unstaged edit, a working tree after `git add`, three edited files, a change in rule order and cold SIV starts. The `worktree-after-add` measurement runs ordinary `siv run`. The edits change JSON whitespace so the facts should remain identical. For each rule order the benchmark primes the cache, records a warm profile, then runs with `--no-cache` to expose first-use costs. Uncached profiles must include SQL timings for every rule. The benchmark primes the original order again before timing warm runs so Z3 sees the original logical model. Each build has its own worktree and cache. Git staging happens outside the timed interval. Add `--compare path/to/siv` to include a compatible reference build with its SQL companion alongside it.

```sh
cargo build --release --locked -p siv-cli -p siv-extract-sql
python3 crates/siv-cli/benches/worktree.py --files 1000 --runs 25
python3 crates/siv-cli/benches/worktree.py --files 5000 --padding 4096 --runs 11
python3 crates/siv-cli/benches/worktree.py --files 1000 --runs 11 --memory --l1
python3 crates/siv-cli/benches/worktree.py --files 1000 --runs 11 --staged
```

`--staged` adds a separate `index` scenario that calls `siv run --staged`. The full golden set allows manual facts, which Git cannot supply. This scenario uses the timeout rule with automatic extractors. It stages a valid timeout and leaves a violation in the working copy. The benchmark checks the working copy fails, the index passes, the reported tree matches Git, and the two versions stay separate. Snapshot materialization is timed. Staging and the control run are outside the timed interval. Compare this series across builds using the same fixture.

`--memory` samples the process tree in a separate run per scenario on Linux. Summed RSS can count shared pages more than once and miss short peaks between samples. `--l1` prints the individual solver queries from both uncached profiles. The benchmark compares the verdicts to the ordinary report with either setting. Record the fixture revision along with the reported binary hashes, workload, Z3 version and scope when comparing builds. These synthetic measurements exercise the golden set and make no claim about other project sizes.

## Comparing source snapshots

A [temporal producer](extractor-contract.md#temporal-inputs) receives two sets of files. The project loads one verifier from the candidate. Its rules, extractor code, bindings and schema apply to both sides. Ordinary rules evaluate the candidate only.

Choose the revision in `siv/runtime.toml` with this illustrative fragment.

```toml
[temporal]
against = "origin/main"
```

| Run | Candidate | Previous snapshot |
| --- | --- | --- |
| `siv run` | Working tree | Merge base of HEAD and configured revision |
| `siv run --staged` | Complete Git index | Same as above |
| `siv run --against HEAD` | Working tree | HEAD |
| `siv run --staged --against origin/main` | Complete Git index | Merge base of HEAD and `origin/main` |

The CLI overrides the configured revision. Both forms require a unique merge base. Use a local branch, remote-tracking ref or commit ID available in the checkout. In CI fetch both histories and check out the candidate head. Comparing the target branch with itself cannot detect a regression in a PR. A missing revision, absent common ancestor or ambiguous merge base stops verification. Use `--against` with a temporal producer. Verifier governance has a separate contract and uses an exact protected revision.

For ordinary rules in a project with a temporal extractor, `siv baseline freeze --against origin/main` and `siv baseline prune --against origin/main` select inputs exactly as `siv run --against origin/main` does. Both use the project default if omitted. Temporal rules remain ineligible for baselines. The separate `siv baseline check --against origin/main` compares baseline files to the exact revision without extracting facts.

A pre-commit hook can use `siv run --staged` even for ordinary projects. This reads the entire staged project, including rules, exceptions, baselines and runtime settings. Stage all local dependencies. Declare local package paths relative to `siv/deps.toml` and keep them in the indexed repository. A staged sibling package can use `../../checks` from a nested project. Keep links in verifier packages, exceptions, baselines, command scripts and declared extractor helpers inside the snapshot. Use bare command names such as `python3` for tools installed on `PATH`. Pin Git dependencies to full commit SHAs, using all 40 or 64 hex digits of the repository’s object format. A path to the live working tree would let an unstaged edit change the result. The index and the reference use Git's stored bytes. Working-tree comparisons preserve local bytes and apply Git's built-in text and ident checkout conversions to the base. For a selected input with a custom filter or `working-tree-encoding`, use a staged comparison. SIV never launches a checkout filter to build the base.

For a repository-local solver wrapper set `[solver].binary` in `siv/runtime.toml` to an explicit relative path such as `./tools/solver`. Project `check`, `run` and `certify` resolve it from the selected project root, even when invoked from another directory. For staged checks and governance, a relative wrapper must resolve to a file inside the selected repository. A staged run uses the indexed wrapper. Governance compares the wrapper bytes in the protected and proposed checkouts and requests review when they change. A bare `z3` uses PATH. Absolute paths stay absolute. Manage installed tools and any additional files read by the wrapper separately.

Staged verification reads local L2 certificates from the original project’s `.siv/cache/l2/`. It computes each key from the indexed package, backend, scenarios and settings. An unstaged edit cannot change this key. If no certificate matches, the backend reports `uncertified`.

The JSON report includes `snapshots.base_commit` for paired runs, `snapshots.staged_tree` for index runs, and `snapshots.previous_targets` with previous file counts per temporal producer. Current counts are in `extractors`.

- Staged runs use a fresh store and reject manual ingestion configuration and `--invalidate-cache`. Local temporal runs follow the [extraction cache controls](#extraction-cache-controls) and retain local manual inputs for ordinary domains.
- Temporal rules cannot take exceptions or baselines. Ordinary rules in the same project keep their usual behavior.
- The governance evaluator can replay paired producer fixtures, including changes to entity correspondence. Full project comparisons with temporal producers remain inconclusive. Keep `--govern` separate from staged or temporal runs.

## Worktree fingerprints

An ordinary `siv run` hashes the files on disk, including edits made after `git add`. Git helps discover tracked files. Staging a file without changing its contents leaves its fingerprint unchanged. Edits to line endings invalidate the cache even when Git normalizes them.

Changes to `TZ`, `LANG`, `LANGUAGE`, `LC_*`, `SIV_*`, `pass_env` or variables forwarded through `SIV_SUBPROCESS_ENV_PASSTHROUGH` invalidate extraction. An empty value differs from an unset variable. The cache stores a digest of these inputs. Upgrading refreshes automatic scopes once and preserves manual facts.

## Extraction cache controls

The following options also control reuse of the last successful L1 consistency analysis.
A hit requires the same active declarative rules and parameters, metamodels, logical
bindings, SIV version and analysis generation, solver path and executable bytes,
scope and timeout. Fact edits, exception changes and baseline edits do not change this
key. SIV still validates those inputs and evaluates the current facts. A failed or
inconclusive check cannot populate this cache. A missing solver is an error even on
an unchanged project. The cache assumes a trusted local store and a self-contained
solver. If a custom wrapper depends on other inputs, use `--no-cache`.

| Command | Read automatic results | Clear existing automatic results | Store new automatic results |
|---|---|---|---|
| `siv run` | Yes | No | Yes |
| `siv run --no-cache` | No | No | No |
| `siv run --invalidate-cache` | No | Yes | Yes |
| `siv run --invalidate-cache --no-cache` | No | Yes | No |

All four modes load manual input and apply current project policy. Ordinary runs can reuse sufficient [evidence](#profiling-an-ordinary-run) when automatic results are available. Bypass uses a temporary store so `siv facts --stats` still describes persisted facts. SIV checks for legacy manual scopes even when bypassing the cache. Invalidation clears automatic facts, verification results and L1 success only after preflight and collision checks, before starting extractors. A later failure can leave the cache empty or partly repopulated. Governance already uses isolated stores and rejects `--invalidate-cache`.

If SIV cannot decode a stored payload, it stops before evaluating rules. Rebuild automatic data with `siv run --invalidate-cache`. Restore damaged manual data from the original JSONL with `siv ingest`, using the same producer and scope. An unreadable database can contain legacy manual scopes. If SIV cannot inspect those scopes, back up both databases and restore the damaged store before retrying, even with `--no-cache`. An external index still needs to be regenerated after source changes.

For local temporal producers, a hit requires the same selected inputs and content on **both** sides. A changed base can force extraction even when you have no local edits. Two branches with identical relevant inputs can share work. Previous facts and correspondence metadata are private to the paired cache. Only current facts appear in `siv facts --stats`. SIV validates both models and evaluates every rule again on a hit, including ordinary rules in a mixed run. A successful L1 check can still be reused. In `--explain` output, `previous.complexity` on a witness denotes its earlier value, even across a rename. Use `--profile` to inspect `cache_hits`, `scopes_extracted` and `scopes_removed`.

A damaged paired entry stops extraction. Rebuild it with `siv run --invalidate-cache` or clear its producer with `siv cache clear --extractor <package-name>`. Both commands discard cached history for the affected entries. The Git index and extractor certification always use disposable snapshots.

## Manual inputs and cache lifetime

For existing producer IDs that cannot be filenames, map the exact ID in `siv/runtime.toml`. Schema paths here are relative to the project root and must stay inside it. Use a directory outside the auto-discovered `siv/ingest/` for mapped schemas. Duplicate declarations for the same ID fail. This also restores access to previously imported scopes without deleting or renaming them.

```toml
[ingest."ci/coverage"]
schema = "siv/schemas/coverage.siv"
```

Alternatively, declare each manual producer in `siv/ingest/<id>.siv` before its first import. The default ID is `manual`. Use one or more metamodel declarations per file. For example, in a disposable project directory, create a producer named `inventory` and import one service.

```sh
mkdir -p siv/ingest
echo 'metamodel inventory { entity Service { name: String } }' > siv/ingest/inventory.siv
echo '{"kind":"entity","type":"inventory.Service","id":"svc","attrs":{"name":"billing"},"source_file":"services.json","line":1}' > inventory.jsonl
siv ingest inventory.jsonl --extractor inventory --scope services
siv facts --stats
```

SIV rejects malformed rows before replacing the previous scope. During a run, it checks stored facts again against their producer schema before applying binder filters. Keep the schema alongside the project even if you have an existing ingest database. To exercise cache lifetime in a configured project, run the following commands.

```sh
siv ingest inventory.jsonl --extractor inventory --scope services
siv facts --stats
siv cache clear
siv run --no-cache
```

The last two commands preserve the manual inventory. Re-ingesting the same extractor and scope replaces its contents, including when the new input is empty. The default scope is the input path or `-` for stdin. Choose different scopes for distinct streams. Automatic and manual facts cannot own the same extractor and scope pair.

- `.siv/cache/facts.db` holds rebuildable extraction results and the last successful L1 key after migration.
- `.siv/data/ingest.db` holds local manual inputs. Keep the original JSONL for recovery or for a fresh worktree. Deleting `.siv/` also deletes these inputs. Exclude `.siv/data/` from shared caches.
- Before deleting a pre-upgrade cache, back it up and run `siv facts --stats` with the new binary. This migrates schema-v2 manual scopes automatically. If the command fails, preserve both files and resolve the reported conflict first. Older layouts with manual inputs require recovery with the original tool.
- Governance continues to use fresh isolated databases. It does not load local manual inputs.

## Verifier governance

Use a source build that includes `siv govern`. The packaged 0.1.1 CLI predates governance. Before comparing revisions, update the [extractor manifests](extractor-contract.md) on both sides.

**Upgrade order for governed projects.** If an executable `backend.toml` targets a declarative rule, remove the extra manifest or move the distinct check to its own opaque rule first. Remove the retired `error_direction` field. Every backend must satisfy both passing and failing expectations. Review and merge the manifest migration under the previous SIV version, including any required approvals. Upgrade the binary once the protected base also meets the new contract. The new loader rejects retired manifests on either side of the comparison. Re-certify opaque replacements with passing and failing scenarios.

`siv init` creates the project policy in `siv/governance.siv`. In a Git checkout, run `siv govern --against origin/main` to see which changes require approval. Both verifiers inspect the same candidate code. Use `siv run --govern` to include this check in local validation. Ordinary `siv run` skips governance.

Both `siv run --govern` and `siv govern evaluate` require L1 on the candidate. Regenerate earlier evaluation reports that skipped L1 before authorization. Both forms use isolated comparison stores.

For CI, `siv init --ci github` installs two optional workflow templates. Keep approval credentials in the authorization workflow. The evaluation template installs Z3. Add any extractor dependencies the two snapshots require before running the protected command.

```sh
siv govern evaluate --report governance-report.json
```

The legacy `--l1` flag is accepted for compatibility. A separate application run can give a different verdict. Authorization checks the candidate result recorded during evaluation.

- `siv govern evaluate --report governance-report.json` records both the governance comparison and the application exit code from the same candidate run. Exit 0 means the report was produced. Check `validation_options` and `validation_exit_code` even when the comparison status is `PASSED`.
- `siv govern authorize governance-report.json` checks that application verdict, the live PR and its approvals. A vote cannot override a failing application. Regenerate reports missing the options or verdict. In the default enforcement mode, only `PASSED` exits 0. Pending or denied requests exit 1, incomplete evidence exits 2 and technical errors exit 3.

Both commands support human, JSON and Markdown output. Use `--report` for a JSON file independent of the console format.

### Reading a verifier comparison

The default `behavioral` policy looks for lost evidence and other protected changes, including failed scenario replay. Select `protection strict` to review executable changes even when observations agree. The base policy governs approval. A stricter engine minimum may apply to a backend.

In the JSON evaluation, each `affected` row reports the effective `protection`. A rule can change while all observed violations and covered tuples survive. For example, raising a limit from 10 to 12 leaves a system containing only values 5 and 20 unchanged. The `rule_edit_without_observed_loss` marker describes this observation. It cannot prove equivalence on future inputs. Check the separate approval requests for replay losses and other reasons.

For lost violations, `lost_examples` links sample fingerprints back to subjects and source locations available in the reference run. If several backends contributed to a rule, merged findings omit location hints when the reporting backend is ambiguous. Paths and lines are hints on the candidate code inspected by the old verifier. The full counts and digests still determine the evidence. If a local package cannot be resolved, check the named snapshot, alias and configured path in `siv/deps.toml` on that side.

### Before requiring the status

Require code owner review for all workflows, CODEOWNERS and the native verifier paths. Changes to extractors, helpers, backends, dependencies or scripts run during setup can forge the unsigned evaluation report.

Test the templates on a PR and require `siv/governance` from the expected GitHub App. Code owner review gates merging. It does not prevent a branch workflow from running. If untrusted writers can run workflows with status write access, selecting GitHub Actions as the source still trusts those workflows. Restrict their status permissions or publish pending and final statuses through a dedicated app accessible only to trusted authorization jobs and require that app as the source.

## Generated command index

Generated by `siv reference` for this checkout (version 0.1.1). Global options appear once. Use `siv <command> --help` for defaults, accepted values and short forms.

```text
siv [OPTIONS] <COMMAND>
  --project <PROJECT> --format <FORMAT> --help --version
siv reference [OPTIONS]
siv doctor [OPTIONS]
siv init [OPTIONS]
  --ci <CI>
siv govern [OPTIONS]
       siv govern <COMMAND>
  --against <AGAINST> --report <REPORT> --reference-path <REFERENCE_PATH> --proposed-path <PROPOSED_PATH> --no-cache --l1
siv govern evaluate [OPTIONS]
  --against <AGAINST> --report <REPORT> --reference-path <REFERENCE_PATH> --proposed-path <PROPOSED_PATH> --no-cache --l1
siv govern authorize [OPTIONS] <EVALUATION>
  --provider <PROVIDER> --repository <REPOSITORY> --pr <PR> --mode <MODE> --report <REPORT>
siv binder [OPTIONS]
  --resolved
siv check [OPTIONS]
  --strict --scope <SCOPE> --can-exist <CAN_EXIST>
siv run [OPTIONS]
  --static --against <AGAINST> --report <REPORT> --reference-path <REFERENCE_PATH> --proposed-path <PROPOSED_PATH> --no-cache --govern --staged --invalidate-cache --jobs <JOBS> --allow-stale --include-baselined --explain --profile
siv baseline [OPTIONS] <COMMAND>
siv baseline freeze [OPTIONS]
  --against <AGAINST> --rule <RULE> --allow-grow --jobs <JOBS>
siv baseline prune [OPTIONS]
  --against <AGAINST> --rule <RULE> --jobs <JOBS>
siv baseline migrate [OPTIONS]
  --rule <RULE>
siv baseline check [OPTIONS] --against <AGAINST>
  --against <AGAINST>
siv facts [OPTIONS]
  --stats
siv cache [OPTIONS] <COMMAND>
siv cache clear [OPTIONS]
  --extractor <EXTRACTOR>
siv emit-rules [OPTIONS]
  --check
siv ingest [OPTIONS] <SOURCE>
  --extractor <EXTRACTOR> --scope <SCOPE>
siv test [OPTIONS] [PACKAGE]
  --integration --rule <RULE>
siv certify [OPTIONS] [PACKAGE]
```
