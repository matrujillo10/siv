# ADR-011: CLI Surface, Exit Codes, and Output Formats

- **Status:** Accepted
- **Date:** 2026-12-15

## Context

`siv` serves three distinct consumers through a single Rust CLI binary (`clap`): humans in local terminals, CI pipelines, and AI coding agents operating in tight edit-verify loops. Commands must stay small, self-explanatory, and expose machine-actionable exit codes and structured output.

## Decision

### 1. Command Surface

```bash
# Onboarding
siv reference [--format json]         # Inspect the installed command inventory outside a project
siv init                              # Scaffolds siv/ directory + adds .siv/ to .gitignore

# Daily execution (local, pre-commit, CI, agents)
siv run                               # Runs all configured checks (static regime in v1) + Guarantee Report
siv run --static                      # Explicit alias of the default: the static regime is the only regime in v1
siv run --no-cache                    # Bypass reads and writes of automatic results
siv run --invalidate-cache            # Clear automatic scopes after preflight and repopulate
siv run --invalidate-cache --no-cache # Clear automatic scopes and leave the cache empty
siv run --jobs 1                      # Run serially, default is available CPU parallelism capped at two
siv run --profile                     # Adds wall-clock and scope metrics to human or JSON output
siv run --format sarif --include-baselined  # Also emit baselined findings in SARIF results[] as suppressed results
siv emit-rules [--check]              # Generates rules.siv.md (--check fails CI if stale)
siv ingest <file | ->                 # Writes manual Fact IR JSONL to .siv/data/ingest.db

# Rule & Binder consistency (L0 inside a package, L1 inside a project)
siv check [--strict] [--scope <k>]   # Runs Model Merger + L0/L1 consistency checks (k >= 1; k = 0 is an error)
siv check --can-exist <scenario.siv> # Checks one scenario for satisfiability (Question #5)
siv binder --resolved                 # Prints flattened effective Binder for debugging

# Baselines for gradual adoption (ADR-013)
siv baseline freeze [--rule <name>] [--allow-grow] [--jobs N] [--against <rev>]   # Record current violations / drop stale entries
siv baseline prune [--rule <name>] [--jobs N] [--against <rev>]                   # Remove stale entries only
siv baseline migrate [--rule <name>]                 # Pure v1 -> v2 format conversion (no evaluation, idempotent)
siv baseline check --against <git-ref>               # Check new files, added entries and frozen measurements

# Package authoring & L2 certification
siv test [package] [--rule <name>]     # Author examples or extractor fixtures, no artifacts
siv test --integration                # Project source fixtures without waivers or baselines
siv certify [package]                    # Certifies rulesets (L0 + scenarios + Z3 diff) or extractors
```

### 2. Output Formats (`--format`)
- `--format human` (default): concise, readable output showing `file:line`, rule ID, reason, and link to self-contained rule docs.
- `--format json`: stable structured JSON matching `siv-ir` (verdicts, cross-regime disagreements, L2 tier, coverage gaps, and structured `ERROR` context including `stderr` excerpts and timeout details).
- `--format sarif` (`v1`): SARIF 2.1.0 output for native PR annotations in code scanning tools (`siv run` only, see amendment 4).

### 3. Semantic Exit Codes

| Code | Meaning | Actionable Signal for CI / AI Agents |
|---|---|---|
| **`0`** | All checks passed (no blocking failures); rules whose violations are all `BASELINED` do not block | Ready to commit / merge |
| **`1`** | Invariant violation (`FAIL`) or L0/L1 conflict | Fix application code, rules, or binder/exceptions |
| **`2`** | Blocking `NO_EVIDENCE` (active `opaque` rule with no Back-end, missing dynamic coverage in `v2`, or unclassified entity under `unclassified => fail`) | Fix missing extracted facts, configure a Back-end, or classify entity in Binder |
| **`3`** | Technical `ERROR` (`.siv` syntax/type error, Back-end/Extractor crash or timeout, missing solver) | Debug tooling, package, or runtime configuration |

**Producer validation.** A missing supply path for a required declarative rule input is a configuration error (exit `3`). See [ADR-010](010-verdict-aggregator.md#validation-of-producer-bindings). A valid mapping can produce zero tuples.

## Consequences

### Positive
- `siv check` works intuitively for both package authors (L0) and project consumers (L1) without requiring users to memorize level numbers in CLI commands.
- Four semantic exit codes let AI agents and CI workflows branch cleanly between code fixes (`1`), missing evidence (`2`), and invalid configuration or technical failures (`3`) without brittle stdout parsing.

### Negative / Trade-offs
- Callers scripting around `siv` must handle non-zero codes `1`/`2`/`3` explicitly if they want to differentiate failures from technical errors (standard `!= 0` checks still treat all three as failing gates).

## Amendments (`v1` / `v2` Surface Alignment)

1. **`v1` Command & Flag Surface:**
   - Added to `v1`: `siv doctor`, `siv facts --stats`, `siv cache clear [--extractor <name>]`, `siv baseline freeze [--rule <name>] [--allow-grow] [--jobs N]`, `siv baseline prune [--rule <name>] [--jobs N]`, `siv baseline migrate [--rule <name>]`, `siv baseline check --against <git-ref>`, `siv run --allow-stale`, `siv run --include-baselined`, and `--format sarif`.
   - `siv doctor` is a report: it exits `0` whether or not tools are missing (it probes the fixed canonical names, not `solver.binary`). Amendment 6 adds the `siv-stdlib` recommendations.
2. **Deferred to `v2` (Hidden/Removed from `v1` `--help`):**
   - `siv run --dynamic` (ADR-006), `siv check --diff` (Semantic Diff), and `siv certify --formal` (Formal L2 Port) are **not part of the `v1` CLI**: the flags do not exist, so `clap` rejects them as unknown arguments (exit code `2` from the argument parser) instead of accepting them as silent no-ops.
   - `siv run --static` is kept as an explicit spelling of the default (the static regime is the only regime in `v1`) so existing CI and agent scripts keep working; it changes no behavior.
   - Manifest counterparts are removed as well and fail loudly at load time with an actionable `unsupported in v1` error: `[probes.dynamic]` in `siv/runtime.toml`, `[templates]` and `version`/registry dependencies in `siv/deps.toml`, `wasm` in `siv.extractor.toml`, `regime = "dynamic" | "live"` in a back-end `backend.toml`, and `siv.template.toml` packages.
3. **L2 Certification Artifacts & `NO_EVIDENCE` for Opaque Rules:**
   - `siv test` typechecks the package and exercises authored examples or extractor fixtures without any certificate writes or revocations. A rule selector uses its fully qualified name. It does not affect project runs or certification.
   - `siv certify <ruleset-package>` writes (or revokes) certification artifacts under `<--project>/.siv/cache/l2/` (ADR-007 Amendment 1); `siv --project <proj> run` reads them from the same place. Run `certify` with the consumer's `--project` so the project's `run` sees the result; extractor packages do not produce artifacts.
   - Exit code `2` also covers an active `opaque` rule with zero configured Back-ends (ADR-010 Amendment 2). `siv run` human output shows `L2: <tier>` per rule (`uncertified`, `empirical`, `differential`, `formal_verified`, `declarative_exact`, or `none` when no Back-end ran); the JSON `l2_tier` uses the same snake_case names.
4. **Baseline commands (ADR-013):**
   - `siv run [--allow-stale]` reads `siv/baselines/<rule>.json` (`schema_version = 2` written; legacy `schema_version = 1` accepted on read when non-empty and homogeneous under one of the two historical `v1` preimages, emitting a migration warning in `baseline_warnings` pointing to `siv baseline migrate`). A matching canonical `v2` `(rule_name, tuple)` fingerprint requires author permission and any frozen ceiling to hold (ADR-013) before it can be `BASELINED`. A breach still blocks verification. A recorded violation that no longer occurs is a stale entry that fails the run (exit `1`, message names `siv baseline prune`) unless `--allow-stale`. Header `params_hash` drift emits a `baseline_warnings` notice while keeping `(rule_name, tuple)` matching. Unknown top-level fields, empty/mixed/tampered `v1` files, or unsupported `schema_version` values fail closed with exit `3`; additional per-entry metadata fields (`BaselineEntry.extra`) are preserved.
   - `siv baseline migrate [--rule <name>]` is the pure, evaluation-free, idempotent `v1` → `v2` format conversion: it does not run extractors or rules, never creates baseline files for unbaselined rules, and never adds or removes recorded debt; it rewrites committed `schema_version = 1` files to `schema_version = 2` preserving every rule, historical `params_hash` header, `tuple`, `source_hint`, and `BaselineEntry.extra`, leaving existing `schema_version = 2` files unchanged.
   - `siv baseline freeze` and `siv baseline prune` are evaluation-based commands, **not** neutral format migrations: `freeze` evaluates the project, creates new baseline files for unbaselined rules without `--allow-grow` (refusing exit `1` to add entries to an existing baseline unless `--allow-grow`), and refreshes `params_hash`; `prune` re-evaluates the project, removes stale entries and refreshes `params_hash` without adding entries. Both commands require conclusive evidence for each selected baseline (ADR-013). An inactive rule with a baseline or inconclusive evaluation of a selected baseline causes exit `3` with no writes. A conclusive update that removes the last entry deletes the file.
   - `siv baseline check --against <git-ref>` reads each working-tree baseline and its version at the ref with `git show <ref>:./siv/baselines/<rule>.json` (through `siv-process`, from the project directory, so a project in a sub-directory of the repository works), validating both historical `schema_version = 1` preimages (including mixed `siv/baselines/` directories) and `schema_version = 2`, and comparing canonical `v2` `(rule_name, tuple)` identities. Exit `1` covers new files, new tuples and retained tuples whose measurement field was added, removed or changed. An edited frozen value under the same field, an unresolvable ref or a non-Git directory returns `3`. Format-only migrations, parameter-hash refreshes alone and removals pass.
   - Every command writes files deterministically (entries sorted by fingerprint, trailing newline) and transactionally across files (pre-validating destinations, staging temp files in the same directory, renaming, and rolling back on error). `--format json` prints a machine-readable summary.
5. **Guarantee Report & `--format sarif` (milestone 5):**
   - `siv run` requires L1 consistency and reports its status (ADR-010 amendment 8). The human report prints, in order: the totals header, the L1 line, the extractors that ran, one block per rule (`[STATUS] rule (L2: <tier>, N entities)`, `[opaque]`, per-Back-end lines when more than the declarative one ran, the attributed extractors, findings, errors), then `Blind spots`, unclassified entities, data-quality errors and opaque rules. A finding with `line` 0 prints the file without `:0`.
   - `--format sarif` prints exactly one SARIF 2.1.0 document on stdout (validated in CI against the official JSON schema) and keeps the exit code of the other formats. It is built with typed `serde-sarif` structs. `tool.driver` is `siv` (crate version, `informationUri` = the repository URL of the workspace manifest) with one rule descriptor per invariant of the run, sorted by id (`shortDescription` = rule summary, `helpUri` when `docs` is an `http(s)` URL, `properties.docs`/`opaque`/`l2Tier`). Each finding is one `error` result (`ruleId`, `ruleIndex`, message, `physicalLocation.artifactLocation` relative to the project root with `uriBaseId` `%SRCROOT%` and `region.startLine` only when the line is known; the entity id is a `logicalLocation`); `originalUriBaseIds["%SRCROOT%"]` is the project root as a `file:` URI. Entities under `unclassified ... => fail | warn` are results of the `siv.unclassified` rule (`error` / `warning`). `ERROR` rules, `NO_EVIDENCE` rules (level `error` when blocking, else `warning`), unattributed data-quality errors and an undecided L1 check are `invocations[0].toolExecutionNotifications`, which have no location to annotate; `executionSuccessful` is `false` exactly when the exit code is `3`. `run.properties.siv` carries the totals, the L1 status and each extractor's declared blind spots. Results are sorted by `(ruleId, file, line, entity, message)`; each result carries the line-independent ADR-013 violation fingerprint as `partialFingerprints["sivViolation/v2"]`. `BASELINED` violations are omitted from `results[]` by default so code-scanning tools do not open alerts for legacy debt; `run.properties.siv.summary` still records `baselined` and `baselinedFindings`, and a `note` notification (`properties.kind = "baselined_omitted"`) reports how many were omitted and names `--include-baselined`. Passing `--include-baselined` emits them in `results[]` with `baselineState` `unchanged` and an `external` / `accepted` suppression naming their baseline file. Stale baseline entries are notifications (`error` when they fail the rule, `warning` under `--allow-stale`), and `baseline_warnings` (parameter-hash drift, orphan baselines, legacy `v1` migration notices) are `warning` notifications (`properties.kind = "baseline_warning"`). If the project cannot be loaded or its graph is invalid, `--format sarif` still prints one valid document (no results, a failed invocation with the error) and exits `1`/`3` as before.
   - `--format sarif` is rejected by every command other than `siv run` as a usage error (exit `2`, nothing on stdout). `siv check` findings are properties of the *rules* (conflicts, dead classes) with no source location, and code-scanning consumers only annotate results that have one, so a SARIF rendering would carry no usable annotation; `--format json` stays the machine format there.
6. **`siv doctor` recommends `siv-stdlib` extractors (milestone 5):** besides the stack detection and the canonical toolset, `siv doctor` looks for the surfaces the first-party extractors cover (ADR-012 amendment 4) and says what to install and how to wire it.
   - **Detection reads real files.** One walk of the project, bounded so it stays fast on large repositories: at most 20 000 files and directories in sorted order, 12 levels deep, `.gitignore` honoured (also outside a git work tree; global git excludes ignored), dot-directories and `node_modules`, `target`, `vendor`, `dist`, `build`, `__pycache__`, `site-packages`, `venv` skipped, and at most 500 YAML files opened, each only for its first 8 KiB. When a cap is hit the report says so (`scan.truncated`, `STOPPED AT THE LIMIT`, `scan.yaml_inspection_truncated`): what was found is then a lower bound, never presented as the whole picture. Nothing is parsed: a YAML file is a Kubernetes manifest when its head has top-level `apiVersion:` and `kind:` and no `{{`; a `kind: Kustomization` is counted apart; a language root is a directory holding a manifest (`pyproject.toml`/`setup.py`/`requirements.txt`, `package.json`/`tsconfig.json`, `go.mod`) with at least one source file of that language under it. The walk also adds nested stacks (a monorepo's `services/api/pyproject.toml`, `db/migrations`, `deploy/`) to `detected_stacks`.
   - **Recommendations** (`stdlib_recommendations`, one per detected surface): `.sql` files → `siv-extract-sql` (surface `data`; targets are the topmost directories holding `.sql` files, which never overlap); Kubernetes manifests → `siv-extract-k8s` (`infra`; one target per top-level directory, since references resolve inside one target; notes about Helm templates and Kustomize overlays); Python/TypeScript/JavaScript/Go projects → `siv-extract-scip` (`code`) plus, per language root, the indexer to run in CI (`scip-python`, `scip-typescript`, `scip-go` from `github.com/scip-code/scip-go`) with the exact command that writes the `index.scip` the extractor reads. Each carries the evidence it rests on, whether the binary is on `PATH` with the first line of its `--version` (`siv-extract-<x> <version>`; `installed` with a null `version` is a build older than the flag), the install commands (`cargo install --path <siv-repo>/stdlib/<x>` and `cargo install --git <repository> siv-extract-<x>`), the starter ruleset (`siv-stdlib-data`, `siv-stdlib-infra`, `siv-stdlib-code`, in `stdlib/rulesets/<surface>` of the siv repository), and a `deps_toml` and `runtime_toml` snippet that load as written.
   - **Trust (ADR-012 amendment 3).** If the project itself contains the package (`stdlib/<x>/siv.extractor.toml`, vendored or the siv repository), the snippet is a `path` dependency and has no `trusted` line. Otherwise it is a `git` dependency with `subdir` (pin it with `rev`), which is external code: the snippet then says `trusted = true`, with the reason, and `trusted_required` is `true`.
   - Missing stdlib binaries are also listed in `recommended_missing`. Human and `--format json` output carry the same data (new fields `scan` and `stdlib_recommendations`; existing fields are unchanged).

7. **Package workflow and command migration.** The former `verify` command
   becomes `check` to distinguish consistency analysis of the rules from a
   verdict on project facts (`run`). All solver options carry over. The former
   `test-l2` command becomes `certify` because it can issue or revoke evidence.
   Use `test` to exercise examples without writing certificates. These changes
   intentionally break scripts at upgrade time. Retiring the spellings together
   gives users and agents one command per operation, including a clear choice
   about whether to change certification state.
8. **Consumer tests.** `siv test --integration` runs each source fixture in
   isolation with the project's producers, real binder and active rules.
   Cases supply `[files]` and, for configured temporal producers, an explicit
   `[previous_files]`. Both snapshots use the consumer's verifier. Neither
   requires a Git checkout. Ordinary producers read only the candidate.
   The command cannot select a package or rule. Every unexpected failure
   blocks the case. Missing inputs or inconclusive checks are errors.
   Order cases by file name and prefer exit 3 over mismatch exit 1.
   Running the suite never writes a certificate.

9. **Installed command inventory.** `siv reference` derives its command paths,
   usage and arguments directly from the installed parser. It runs without
   project discovery. Its JSON schema has its own version and reuses the
   build identity of `siv run`. [Agents and the documentation build](../reference/cli.md#inspect-the-installed-cli)
   can inspect flags even when a packaged release and a development build
   share a version string.

## Amendment — Revision selection for temporal source comparisons

[Temporal extraction](012-formal-extractor-contract.md) measures the net source change on a branch. Use the unique merge base of HEAD and the requested revision, regardless of whether that revision comes from the project default or an explicit temporal `siv run --against`. The complete working tree or index is the candidate. A missing or ambiguous base blocks comparison. Baseline freeze and prune evaluate the project and follow this same selection for temporal inputs.

Suppose `main` advanced from A to B while the topic branch advanced from A to C. Running on C against `main` compares the local candidate with A. Running against HEAD compares with C. Using B for a topic-branch measurement would attribute unrelated upstream changes to the author.

Protected checks have a different responsibility. An explicit `siv baseline check --against main`, `siv govern --against main` or `siv run --govern --against main` must protect B. Substituting A would hide subsequent changes to the protected verifier or its baselines. Preserve those exact-revision contracts and reject combined temporal and governance evaluation until both checks can identify their evidence independently. Never silently reuse one revision for two roles.
