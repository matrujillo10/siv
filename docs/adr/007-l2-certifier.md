# ADR-007: `L2 Certifier` (Rule and Extractor Fidelity Certification)

- **Status:** Accepted
- **Date:** 2026-12-15

## Context

`siv` requires **L2 fidelity evidence** for every check and extractor so consumers can audit behavior cheaply without trusting author-written tests blindly, while also avoiding coupling stack-agnostic Rules to any single programming language or extractor.

## Decision

`siv certify` certifies fidelity across two targets—**Rules** and **Extractors**—and reports an explicit certification tier in the Guarantee Report.

### 1. Rule Certification

*(Declarative SQLite Back-ends are L2-exact by construction — `declarative_exact` — while still running Tier 1 scenarios to verify human intent.)*

1. **Tier 1 — Auditable Empirical Scenarios (Mandatory Floor):**
   - Use [per-rule expectations](#shared-author-scenarios) in `l2/scenarios/*.siv` for every package.
   - Keep human-readable scenarios for both ordinary examples and permanent regression cases, including author-supplied mutants.
   - `siv` type-checks scenarios against the Metamodel and lowers them internally to `Fact IR` to feed the Back-end.
   - The scenario's `expect` names the intended outcomes for the rules under test. The shorthand `expect pass` requires every rule to pass.
2. **Internal SMT and SQL agreement for declarative rules**
   - Z3 synthesizes bounded positive and negative models. The SQL evaluator must reproduce each expected result. Opaque implementations use the explicit scenarios alone.
   - **Overlapping subsets in a synthesized world.** One active root slot produces one entity. Its most specific memberships can include several sibling branches. For an overlap, the decoder builds a local binding to all those types. The SQL evaluator uses this projection. The source name encodes the sorted set to distinguish worlds during deduplication. Ancestors follow the same projection rules as a project run. No relation supplies membership. The synthetic names are private to the replay and introduce no new fixture or extractor syntax.
   - **SMT ↔ SQL cross-check:** every Z3 world is first evaluated by the declarative SQL oracle (the rule's own `eval_declarative_rule` over the world projected into SQLite). It must `PASS` every positive world (with at least one tuple satisfying the guard) and `FAIL` every negative one. Any difference is a `SEMANTICS_MISMATCH` (Amendment 2): an internal `siv` error, never attributed to the Back-end.
   - For opaque rules a false positive is a finding on a passing example. A false negative is a missed violation on a failing example. Either discrepancy blocks certification.
3. **Tier 3 — Machine-Checked Formal Proof (Optional Upper Tier, `v2`):**
   - Authors may attach a formal equivalence proof (e.g., Lean 4 in `l2/formal/`). A future `siv certify --formal` will invoke the proof checker mechanically and verify zero `sorry`/extra axioms, certifying `formal_verified` without trusting the author. **Not implemented in `v1`:** the flag does not exist and `siv certify` runs scenarios and internal agreement checks.

### 2. Extractor Certification (Mitigating the TCB)

- Every immediate directory under `l2/fixtures/` is a fixture with its own `expected.facts.jsonl`. Choose descriptive names. We recommend `small/` for quick human audit, `medium/` for realistic edge cases and `large/` for scale testing.
- At least one selected input file across the suite is required. Individual fixtures may select zero files. Across matching fixtures, demonstrate each declared output entity type and each relation at least once. Types listed in `reference_types` belong to other producers and must never be emitted here.
- Compare entities by ID and relations as a multiset, preserving endpoint order. Reject duplicate entity IDs within a fixture, including identical records and IDs shared across file scopes. Compare source paths and lines exactly. Resolve unambiguous relation abbreviations in the producer's schema. The first difference is deterministic regardless of record order.
- Extractors declaring `cache_scope = "per_file"` must also pass an automatic **incremental determinism test**: on a scratch copy of the fixture, a real input file is modified, re-extracted incrementally, and the result must match a full clean extraction; unmodified files must yield byte-identical records (Amendment 2).
- *(`v2`)* System Templates (not part of `v1`) will additionally run end-to-end integration fixtures exercising real Extractors + Binder + Rules together.

### Local documentation

Rule certification warns when a local `docs` file is absent relative to the package root. It ignores link fragments, makes no network requests and awards certification independently of these warnings.

### Guarantee Report L2 Tiers
Current reports use `uncertified`, `empirical` (author scenarios) and `declarative_exact` (intrinsic). See Amendment 1 for the ordering and historical tiers.

## Consequences

### Positive
- Human reviewers audit crisp `.siv` `scenario` blocks instead of raw JSONL or hundreds of lines of Back-end code.
- Rules remain 100% stack-agnostic while TCB risk is mitigated directly on Extractors.
- Generated declarative worlds supplement the authored examples and test SMT/SQL agreement.

### Negative / Trade-offs
- Requires implementing scenario parsing/lowering in `.siv` and blocking-clause model enumeration in the Z3 adapter.

## Amendments (`v1`)

1. **Real Certification Tiers, Total Order, and Artifacts:**
   - **Tier order (explicit, never derived from declaration order):** `uncertified (0) < empirical (1) < differential (2) < formal_verified (3) < declarative_exact (4)`. `uncertified` is the floor: a programmatic or formal Back-end for which no valid certification exists. `declarative_exact` is *intrinsic*: the declarative compiler **is** the semantics of the rule, so declarative Back-ends need no artifact and are always `declarative_exact`. It sits at the top of the order only so that it is the neutral element of the minimum taken by the Verdict Aggregator (ADR-010): `min(declarative_exact, X) = X` for every custom Back-end tier `X`.
   - **Current tiers.** Every executable backend implements an opaque rule. It must match the passing and failing scenarios attributed to that rule to earn `empirical`. Without a valid artifact it remains `uncertified`. The rank preserves historical tier names. SIV can decode historical artifacts for declarative extensions. Creation, persistence and lookup each require an opaque rule and the `empirical` tier. A `formal` command implements an opaque rule and earns this same tier. This API change preserves existing opaque certificate keys.
   - **Artifact:** when the whole package certifies (exit `0`) and a custom Back-end certifies on both scenario outcomes, `siv certify` writes `<project>/.siv/cache/l2/<key>.json`, where `<project>` is the `--project` root (default: current directory) — the same project whose `siv run` reports the tier. The write is atomic (temp file + rename). When certification fails, any artifact stored under the Back-end's current key is revoked (deleted), so a regression cannot keep a stale tier. Capture the keys before running Z3. A technical abort during analysis or evaluation, including an inconclusive consistency check, revokes these same keys before exit 3. Testing a package with `siv test` never changes its certificates.
   - **Key.** SIV hashes the canonical JSON of these inputs with SHA-256 and uses the lowercase hex digest as the key.
     - `format_version`, `siv_version` and `lock_digest` identify the artifact contract, SIV release and compiled workspace dependency lock.
     - `rule`, `rule_kind`, `backend_id` and `backend_fingerprint` identify the rule and executable. The fingerprint includes the Back-end package and manifest-referenced files using the same exclusions as the extractor cache (ADR-012).
     - `rule_digest` binds the opaque rule’s metamodels. `schema_digest` covers enum variants, entity fields and optionality, subsets and relations. These digests ignore source spans. Opaque rules have empty `params`. A certificate for a retired declarative extension cannot transfer to an opaque rule with the same name because `rule_kind` is part of the key.
     - `evidence.scenario_digest` covers each directly contained `.siv` file in `l2/scenarios/`, sorted by filename. SIV captures the filename and file contents once and tests the same bytes. Expectations and source lines affect identity. Checkout paths, timestamps, READMEs and generated reports are irrelevant.
     - `evidence.solver_scope` and `evidence.models_per_polarity` record the requested scope and synthesis budget. The CLI uses six models per polarity. Runtime can check this identity without launching Z3. The artifact records the requested evidence policy, not the installed solver binary or a log of generated worlds.
   - **Artifact JSON.** `{"format_version": 9, "key": "<sha256>", "tier": "empirical", "inputs": { ...the fields above... }}`. No timestamps.
   - **Compatibility.** Versions 9 and 10 supersede versions 7 and 8 and require per-rule evidence. Version 10 keeps the Apple Silicon interpreter separate. Re-run the whole package certification after upgrading. Changing the suite invalidates the tier immediately, even before recertification. An artifact at a different key can remain on disk and is only applicable if all original inputs return. Failed certification revokes the current key.
   - **Command file migration.** The [argument identity update](012-formal-extractor-contract.md) changes the key of every formal Back-end because the resolved program is always an input. It also changes the key of a programmatic Back-end with an explicit `.pyc` entry. The certificate format is unchanged. Expect an opaque result cache miss and an `uncertified` tier until you run `siv certify` on the whole ruleset again.
   - **`siv run` never trusts a tier it did not re-derive:** it recomputes the key from the current Back-end package, rule, suite and policy, loads only `<key>.json`, and requires `key`, `inputs` (field by field) and `format_version` to match and `tier` to be a certifiable tier. Absent → `uncertified`. Corrupt, tampered, or unreadable → `uncertified` plus a `warning:` on stderr (the report on stdout stays valid JSON).

2. **L2 Differential Hardening (`siv certify` on rulesets and extractors):**
   - **Non-vacuous, observably distinct worlds (`analyzer.rs::synthesize_models`):** a positive world must satisfy every rule and exercise each ordinary selection (`exists for-vars: when`, or a non-empty `for` domain without guard). A prohibition passes when its selection is empty, including in an empty world. A negative world for a prohibition must contain a matching tuple. Blocking clauses range over the **observable projection** — the membership of every `(type, slot)`, binary relations between live slots, and presence/value of the fields of live slots — never over constants of non-live slots, which Z3 assigns arbitrarily and which no Back-end can see. Live slots of each root entity type form a prefix (`in_T_{i+1} => in_T_i`), which only removes relabelings of the same world. The legacy `differential_worlds_tested` field is zero. The built-in cross-check reports positive and negative worlds separately.
   - **Scopes `2..=5`:** declarative worlds are synthesized at every scope `k` in `2..=min(5, solver scope)` (the CLI default scope `6` therefore yields `2..=5`), `N` per polarity in total, drawn round-robin across scopes. Sources are labeled `z3:positive@<k>#<i>` / `z3:negative@<k>#<i>`.
   - **Coverage of positive worlds.** When the SQL oracle confirms a positive world, `positive_worlds_coverage_kind` identifies its counting domain. The field is absent if no positive world was confirmed. `positive_worlds_exercising_guard` counts the positive worlds with a nonempty domain after filtering. This includes witnesses for leading existential quantifiers. For a `global` aggregate there is no subject count, so the counter stays zero. For a prohibition a positive world must contain no matching subjects.
   - **`SEMANTICS_MISMATCH`:** raised when the SQL oracle contradicts the Z3 encoding on a synthesized world (positive world not `PASS`, ordinary positive world with zero guard coverage, negative world not `FAIL`). It is reported as a discrepancy of kind `SEMANTICS_MISMATCH` carrying the reason, the lowered rule and the world facts (JSONL); counted in `semantics_mismatches`; it moves none of FP/FN/ERR; certification fails. Each `declarative:<rule>` summary includes its Z3 world counts and any mismatches.
   - **Per-rule Tier 1 expectations.** Check every backend against its rule’s authored result. An unlisted rule must still succeed. Its success counts toward `scenarios_skipped` and earns no credit.
   - **Sample cap:** at most 10 samples (`MAX_DISCREPANCY_SAMPLES`) of Back-end scenario discrepancies, and separately at most 10 `SEMANTICS_MISMATCH` samples are reported; the counters (`false_positives`, `false_negatives`, `technical_errors`, `semantics_mismatches`) always count everything.
   - **Extractor incremental determinism (`per_file`):** on a scratch copy of the fixture with the most input files (the original fixture is never touched): (1) two clean (`--no-cache`) extractions of identical input yield identical *full* records (id, type, attributes, `source_file`, `line`, per scope); (2) a cached cold run equals the clean run and an immediate cached rerun re-extracts nothing and changes nothing; (3) for up to three files (first, middle, last) a trailing newline is appended to that file only, the incremental run must re-extract exactly that scope, equal a clean extraction of the modified input, and leave every unmodified file's records byte-identical (the modified file's records may differ). Extraction failures on the scratch copy fail the check. The result is reported as `incremental_determinism_passed` with an explanatory `incremental_determinism_detail`.
   - **Report surface (`siv certify --format json`):** per Back-end summary, new fields `scenarios_skipped`, `positive_worlds_tested`, `positive_worlds_exercising_guard`, `negative_worlds_tested`, `semantics_mismatches`; new discrepancy kind `SEMANTICS_MISMATCH`; extractor report field `incremental_determinism_detail`.

### Opaque evidence and extractor targets

Every opaque rule needs an executable backend. Each such backend must match both passing and failing scenarios. Missing backends appear in `opaque_without_backend`. A declarative manifest cannot supply evidence for an opaque rule. With no applicable evidence, certification fails and the CLI revokes any existing artifact for the tested backend key.

A scenario may exercise multiple opaque rules. Name each expected failure independently, even if a declarative rule also fails on the same input.

An expected violation never terminates the scenario early. An evaluation error in another rule blocks certification regardless of declaration order. Each executable backend needs credited scenarios of both outcomes.

An extractor relation with a nonempty array of destinations represents one unary edge per destination. L2 checks each known endpoint against the declared parameter type, as in the runtime projection.

### Evidence from shared author scenarios

`siv --format json certify <ruleset>` reports `scenarios[].observations` for each completed execution. Each observation identifies the rule and backend, the actual status, the number of findings, the evaluation count where available and its `coverage_kind`. An unknown count stays null. A global check can have a meaningful result without a subject count.

Consider two rules requiring positive values for `v` and `w`. An example with `v = 1` and `w = -1` satisfies the first rule and violates the second. Both outcomes accompany the package failure. The measurements come from the existing evaluation of the example. A backend that never executed contributes no observation. Solver-generated worlds have separate counts.

Compare observations with the asserted outcomes for each rule. Multiple rules may fail together, and a package-wide failure alone cannot identify which rules fired.

## Shared author scenarios

Packages migrate as a unit by placing [scenarios with named expectations](../spec/siv-language.md) in `l2/scenarios/`. Current suite files may contain only `scenario` declarations. Package files supply the entire policy. The same check applies to focused testing, certification and lookup of opaque backend evidence. [Governance replay](014-verifier-governance.md) takes only scenarios from the protected base, so a project can move old helpers into production files without losing the original witnesses. A legacy certificate keyed to a suite with extra declarations cannot confer a tier. Runtime reports a warning and the backend stays `uncertified`. The shared suite must demonstrate both passing and failing outcomes for every rule. Subject rules also need a nonempty passing selection, except explicit prohibitions. Only an author assertion supplies credit. Unlisted successes and generated worlds do not meet this requirement. Every unexpected failure or technical error blocks the suite.

`scenarios[].expected_rules` records the author assertions, including the expansion of `expect pass` to all rules. The package verdict can agree while individual observations disagree. Check `scenarios[].passed` for the combined result. `missing_expectations` identifies rules without sufficient witnesses. Move all existing cases together. Retired directories and bare `expect fail` are errors in package suites.

In a mixed scenario each executable backend is judged against the expectations for its own opaque rule. Generated worlds cross-check declarative rules only. Governance protects the shared files and replays the original assertions along with the original facts.

## Formal commands across checkouts

`siv test`, `siv certify` and `siv run` use the selected project as the
working directory for a formal backend. Under `--staged` the verifier
and command files come from the index. Governance uses the verifier
snapshot for the working directory, which may differ from the system
under evaluation. Isolated runs supply their own temporary directory
and the corresponding `SIV_*` roots.

A bare executable such as `python3` comes from the child process's
`PATH`. Use an explicit path such as `./check` to launch a local
program. For explicit programs and file arguments, a file in the
backend package takes precedence over one relative to the project.
Other arguments pass through unchanged.

The certification key includes the backend package and each command
file's position, spelling, package membership and content. A temporary
checkout name never enters this key. For example, after certifying
`["python3", "tools/check.py"]`, editing the project script invalidates
local evidence. Staged verification keeps the previous tier until the
edit is staged. Re-certify formal backends after this change. The
previous key did not always include project-relative files.
