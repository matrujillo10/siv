# ADR-013: Monotonic Baselines and Stable Violation Fingerprints

- **Status:** Accepted, implemented (see Implementation Notes)
- **Date:** 2026-12-17
- **Target:** `v1`

## Context

Adopting an invariant verifier in an existing codebase fails if CI blocks on pre-existing violations on day one. Teams need **monotonic (ratchet-only) baselines**: existing violations are recorded once, CI blocks any **new** violation immediately, and fixed violations tighten the baseline so they cannot silently regress later.

Keying baselined violations by `source_file:line` breaks on every routine refactor (adding an import or helper shifts line numbers and turns known legacy violations into false "new" violations).

## Decision

**Author opt-in.** Rule bodies may declare `allow baseline`. Without it, projects cannot freeze or apply debt for that rule. Bulk plans skip ineligible rules. An explicit request, or a retained file for a rule without permission, fails with exit 3. Removing permission requires explicit removal of that file. This applies to ordinary prohibitions and opaque rules. Under [ADR-015](015-temporal-rules.md), temporal rules and temporal prohibitions are always ineligible. An explicit freeze fails and bulk freeze skips them. Existing governance approval requirements still apply.

**Optional ceiling on inherited debt.** The declarative form `allow baseline when f.complexity <= baseline.f.complexity` retains one required integer from a top-level subject in the optional top-level `frozen` object. The key combines a zero-based tuple position and field (`0.complexity`), so a purely lexical rename preserves the grant. Reports retain the local variable name. The measurement is independent of tuple identity. Only a matching current value at or below that ceiling may consume the entry. A violation over the ceiling keeps the entry live and blocks verification. Explicit exceptions retain precedence. The CLI preserves the original on refresh, and comparisons against a trusted base reject edits to the value of a retained field. Adding, removing or replacing the field changes the grant and goes through the existing baseline policy. Affected tuples appear as both old grants lost and new grants gained. Canonical violation fingerprints stay stable. An ordinary run trusts its local baseline. This decision permits equality and does not require comparing against an intermediate improvement.

**Wire format.** Schema version 2 still names the same violation fingerprint scheme. Measured files alone add `frozen.field` and `frozen.values`. The field is common to the rule. Values map each entry fingerprint to its original signed integer. Missing or extra identities invalidate the file. Older readers reject unknown top-level keys, so they fail safely on measured files. Version 1 files cannot carry measurements. Entry annotations, including any field called `frozen`, retain their meaning as user metadata across migration and refresh. They never grant permission.

Only declarative findings carry the selected subject measurement. Project loading rejects a custom executable backend attached to a rule with a ceiling. Freeze refuses to create a grant without the required reading, even with `--allow-grow`.

### 1. Stable Canonical Violation Fingerprint

Every static violation emitted by `siv` carries a deterministic, line- and parameter-independent fingerprint keyed by the **rule name** and the **violating bound tuple**:

```text
params_hash = sha256(canonical_sorted_json(resolved_rule_params))  # header audit metadata only
fingerprint = sha256(
  "v2\x00"
  + rule_name + "\x00"
  + bound_tuple_ids.map(id => utf8_byte_len(id) + ":" + id + "\n").join("")
)
```

Where:
- `rule_name`: canonical dotted rule identifier (e.g., `multi_tenant.require_column`).
- `bound_tuple_ids`: ordered list of canonical entity IDs for all top-level `for` variables in the violating tuple (for 0-variable global rules such as `acyclic`, this list is empty and `rule_name` uniquely identifies the violation).
- `params_hash`: SHA-256 of the canonically sorted resolved parameter map, stored **only in the baseline file header** as audit metadata (not inside the violation fingerprint). When a rule's parameters change, `siv run` emits a warning in `baseline_warnings` while continuing to match entries by `(rule_name, bound_tuple_ids)` so pre-existing debt stays `BASELINED`, newly caught violations fail as `FAIL`, and resolved violations become stale for `prune`. `freeze` and `prune` refresh the header's `params_hash`.

`source_file` and `line` are stored as **informational metadata only** (for human review) and are **never** part of the fingerprint hash.

### 2. Baseline Storage Format (`siv/baselines/`)

Baselines are committed to the repository under `siv/baselines/<rule_name>.json` (sorted deterministically by fingerprint):

```json
{
  "schema_version": 2,
  "rule": "multi_tenant.require_column",
  "params_hash": "sha256:...",
  "entries": [
    {
      "fingerprint": "sha256:...",
      "tuple": ["postgres:public.legacy_orders"],
      "source_hint": "migrations/001_init.sql:14"
    }
  ]
}
```

### 3. Precedence Against `exceptions`

Typed `exceptions` (in `siv/exceptions.siv`) are evaluated **before** baseline matching:
- An exempted finding still witnesses its original baseline entry. Both `freeze` and `prune` retain that entry until a conclusive evaluation shows the underlying violation has disappeared. Removing the exception restores the recorded coverage.
- Exempted findings cannot create new entries, even with `freeze --allow-grow`.
- Baselines apply strictly to unexempted `FAIL` violations.

### 4. Enforced Ratchet Semantics & CLI

- **`siv baseline freeze [--rule <name>] [--allow-grow]`:**
  - Creates a baseline file if none exists yet, or updates an existing baseline by removing stale entries.
  - **Refuses to add new fingerprints** to an existing baseline unless `--allow-grow` is passed explicitly, preventing accidental silent waivers.
- **`siv baseline prune [--rule <name>]`:** removes all stale entries (fingerprints in the baseline that no longer occur in the current run) without ever adding new entries.
- **`siv baseline migrate [--rule <name>]`:** pure, evaluation-free format conversion from legacy `schema_version = 1` (either historical `v1` preimage) to `schema_version = 2`. Preserves every rule, historical `params_hash` header, `tuple`, `source_hint`, and per-entry metadata without running extractors, creating baseline files for unbaselined rules, or adding/removing debt; idempotent on already-`v2` files.
- **`siv baseline check --against <git-ref>`** compares working-tree baselines with that exact revision. New files, new fingerprints and changes to the measurement field of retained grants need review (exit `1`). Editing a frozen reading for the same field and grant is invalid (exit `3`).
- **`siv run` with baselines present:**
  - Apply explicit exceptions first. A remaining violation blocks if the fingerprint has no entry or the current value exceeds its recorded ceiling.
  - A matching entry that satisfies its measurement condition, if any, covers that finding. When every remaining violation is covered, the rule reports **`BASELINED`**.
  - **Stale entries tighten the ratchet:** baseline entries that no longer occur **fail CI by default** (`FAIL` / exit `1`, instructing the developer to run `siv baseline prune`) so fixed violations cannot leave dormant waivers that silently allow future regressions. Local iteration may opt out explicitly via `--allow-stale`.

## Consequences

### Positive
- Routine edits, reformatting, and line shifts never invalidate legacy baselines.
- Enforced stale-entry pruning + `--allow-grow` refusal + `baseline check --against` make the ratchet mechanically real rather than advisory.
- Baseline files are small, deterministic, and easy to audit in PR diffs.

### Negative / Trade-offs
- Requires extractors to emit stable canonical entity IDs (e.g., `k8s:<namespace>/<kind>/<name>`, `postgres:<schema>.<table>`) rather than ephemeral file-line IDs.
- **Extractor ID renames:** if an extractor changes its canonical ID format, old fingerprints become stale and renamed entities appear as new `FAIL`s; migrating requires an explicit `siv baseline freeze --allow-grow` commit.
- Multi-variable declarative queries must preserve the full violating tuple rather than collapsing to `SELECT DISTINCT first_var`.

## Implementation Notes (`v1`)

Implemented in `crates/siv-runner/src/baseline.rs` (fingerprints, files, matching, `freeze`/`prune`/`check`), `crates/siv-runner/src/run.rs` (wiring) and `crates/siv-cli/src/baseline_cmd.rs`. Decisions made where the text above left room:

1. **One finding per violating tuple.** The declarative evaluator selects the ids of all top-level `for` variables (`SELECT DISTINCT`, ordered by them) and emits one `Finding` per tuple, with `tuple` = those ids in declaration order and `entity_id` = `tuple[0]`. A 0-variable rule has an empty `tuple` and `entity_id` `__system__`. The finding message gains `; tuple: a, b` for rules with several variables. The reconciliation of Back-end findings with exceptions (ADR-005) still keys on `entity_id`: a first entity is waived only if no tuple starting with it survives.
2. **Back-end findings.** The Back-end protocol (ADR-005) reports only `entity_id`, so such a finding is fingerprinted with `[entity_id]` (never an invented tuple). For a rule with several `for` variables a Back-end finding therefore covers all tuples starting at that entity, and can coexist with the finer declarative ones. An optional validated `tuple` field in the protocol is a possible later extension.
3. **Byte layout (`v2`, with legacy `v1` transition).** `params_hash` is `sha256:<hex>` of the canonical JSON of the resolved parameters (object keys sorted at every level, no whitespace, `{}` when there are none) and lives only in the baseline file header as audit metadata. The current `v2` `fingerprint` is `sha256:<hex>` of the bytes `"v2" 0x00 rule_name 0x00` followed by each tuple id encoded as `<utf8_byte_len>:<id>\n` (empty after the second `0x00` for a global rule). Length-prefixing prevents delimiter collisions for any entity id content. Legacy `schema_version = 1` files exist in two historical preimages: the original `main` format (`"v1" 0x00 rule_name 0x00 params_hash 0x00` + length-prefixed tuple ids) and the interim unparameterized `v1` format (`"v1" 0x00 rule_name 0x00` + length-prefixed tuple ids). Unit tests pin both `v1` and `v2` against vectors computed independently with Python's `hashlib`.
4. **Computed once, on the host.** Fingerprints are stamped on Back-end findings after exceptions and reconciliation and before aggregation; the findings of one rule are then de-duplicated by fingerprint (first reported wins), so several Back-ends reporting one tuple yield one finding.
5. **File validation, metadata preservation, and `v1` → `v2` transition.** `siv` writes `schema_version = 2` files (`v2` fingerprints) and accepts both `schema_version = 1` and `schema_version = 2` on read (including mixed `siv/baselines/` directories where different rule files use different historical `v1` variants or `v2`, both in the working tree and in Git refs read by `check --against`). A `schema_version = 1` file must be non-empty and homogeneous under one of the two historical `v1` preimages:
   - *Parameterized `main` `v1` (M):* every entry matches `fingerprint_v1(rule, params_hash, tuple)`, which cryptographically binds `params_hash` as well as `(rule, tuple)` (editing `params_hash` or any tuple fails closed with exit `3`).
   - *Unparameterized interim `v1` (N):* every entry matches `fingerprint_v1_unparameterized(rule, tuple)`, which authenticates `(rule, tuple)` integrity against `entry.fingerprint` but **does not bind header `params_hash`** — that historical format never included `params_hash` in its preimage, and migrating N → `v2` preserves its recorded `params_hash` verbatim without being able to recover that cryptographic binding.
   - *Invalid `v1` files:* empty `schema_version = 1` files (`entries: []`, never produced by genuine `siv` builds and having an indeterminate historical `v1` scheme), files mixing M and N entries, and entries matching neither historical `v1` formula all fail closed with explicit diagnostics (exit `3`).

   To convert committed `v1` files cleanly without re-evaluating the project or changing recorded debt, run **`siv baseline migrate [--rule <name>]`**: it never runs extractors or rules, never creates new baseline files for unbaselined rules (unlike `freeze` on partially baselined projects), preserves stale and inactive entries, preserves every rule, historical header `params_hash`, `tuple`, `source_hint`, and additional per-entry metadata (`BaselineEntry.extra`, such as `owner`, `reason`, or `ticket`), and is idempotent. `siv baseline check --against <ref>` compares canonical `v2` `(rule_name, tuple)` identities across M-`v1`, N-`v1`, mixed directories, and `v2`, so `siv baseline migrate` produces zero growth while any newly added tuple fails. `freeze` and `prune` are evaluation-based commands (not neutral format migrations): they re-evaluate rules, refresh header `params_hash`, and update/delete entries according to the current run (`freeze` also creates new baseline files for unbaselined rules without `--allow-grow`). Unknown top-level fields, a `rule` that differs from the file name, malformed or duplicate fingerprints, unsupported `schema_version`, and entries whose fingerprint does not match their `tuple` are errors (exit `3`), never ignored. Entries are kept sorted by fingerprint; `source_hint` (`source_file:line` at freeze time, informational) and extra per-entry metadata are preserved when an entry is kept and never overwritten. A file left with no entries by `freeze`/`prune` is deleted. Multi-file plan application (`apply_plan`) validates all destinations up front, stages writes to temporary files before replacing any live file, and rolls back already-applied files on error so a failure on a later file does not leave partial updates behind.
6. **Statuses, stale entries, params.** `BASELINED` is a new consolidated status (non-blocking, exit `0`); stale entries are judged only for conclusive rules and fail the run unless `--allow-stale`; when a baseline header's `params_hash` no longer matches the rule's resolved parameters, `siv run` emits a warning in `baseline_warnings` and still matches entries by `(rule_name, tuple)` fingerprint (so pre-existing violations on the same `(rule_name, tuple)` remain `BASELINED`, newly caught tuples fail as `FAIL`, and resolved violations become stale). Carrying an existing waiver across a parameter change on the same `(rule_name, tuple)` is an explicit ADR-013 policy choice separate from the `v1` → `v2` file-format transition; governing parameter edits themselves belongs to ruleset review (`siv/ruleset.siv`). `freeze` and `prune` refresh the header's `params_hash`; `check --against` compares strictly by canonical `(rule_name, tuple)` identity and never reports growth just because parameters changed. Precedence and report fields are specified in ADR-010 amendment 7 (`REPORT_SCHEMA_VERSION` is `2`).
7. **`freeze`/`prune` semantics.** Both evaluate the project and are all-or-nothing: if any selected rule is not conclusive (`ERROR`, `NO_EVIDENCE`) `freeze` refuses (`prune` refuses only for rules that have a baseline), and if `freeze` would add entries to an existing baseline without `--allow-grow` nothing is written and the new violations are listed. Creating a baseline for a rule that has none needs no flag. Only unexempted `FAIL` findings are ever recorded. A selected file whose rule is absent or inactive lacks a conclusive evaluation. Both commands preserve it and refuse the whole plan with exit `3`, including with `--allow-grow`. Restore the rule to re-evaluate the entries, use `--rule` for an independent active rule, or explicitly remove the file in the change retiring the rule. This keeps intentional retirement visible for review. A failing Back-end must identify at least one finding before the rule can support pruning (ADR-010).
8. **`check --against`.** Read each working-tree baseline and its version at the ref via `git show`. Report new files, additions and changed measurement fields separately. Reject edited values under unchanged fields. Deleted files and removed entries pass.

Not implemented: the optional Back-end `tuple` field (decision 2).

## Migration across the baseline permission change

When the reference predates author permission, governance excludes unauthorized files from its accepted debt after validating their structure. This keeps the raw findings available for comparison. Restoring permission on the candidate is new debt for approval purposes.
