# ADR-007: `L2 Certifier` (Rule and Extractor Fidelity Certification)

- **Status:** Accepted
- **Date:** 2026-12-15

## Context

`siv` requires **L2 fidelity evidence** for every check and extractor so consumers can audit behavior cheaply without trusting author-written tests blindly, while also avoiding coupling stack-agnostic Rules to any single programming language or extractor.

## Decision

`siv certify` certifies fidelity across two targets—**Rules** and **Extractors**—and reports an explicit certification tier in the Guarantee Report.

### 1. Rule Certification (Stack-Agnostic, Three Progressive Tiers)

*(Declarative SQLite Back-ends are L2-exact by construction — `declarative_exact` — while still running Tier 1 scenarios to verify human intent.)*

1. **Tier 1 — Auditable Empirical Scenarios (Mandatory Floor):**
   - For shared suites use [per-rule expectations](#shared-author-scenarios) in `l2/scenarios/`. The package-level convention below applies to legacy suites.
   - Authors write human-readable **`scenario` blocks in `.siv`** (never raw JSONL) inside `l2/positive/`, `l2/negative/`, and `l2/mutants/` (which permanently capture community-reported bypasses / reward-hacking regressions).
   - `siv` type-checks scenarios against the Metamodel and lowers them internally to `Fact IR` to feed the Back-end.
   - The scenario's `expect` is a **package-level** expectation (all rules together) and is checked against the declarative oracle for the whole package. Each Back-end, however, is compared with **its own rule's** verdict: the oracle evaluates that single rule on the scenario facts (Amendment 2). A scenario that only violates another rule therefore never makes a correct Back-end fail.
2. **Tier 2 — Oracle-Guided Differential Testing (Automatic for Formal Rules with WASM / Formal Back-ends):**
   - Combines two deterministic, LLM-free generators using the `.siv` Front-end as the exact ground-truth oracle:
     - **Bounded solver synthesis:** Z3 generates up to $N$ *observably distinct* positive models (`Formula` **and** `exists for-vars: when` — the rule's guard is exercised at least once; for a rule without `when`, at least one tuple of its `for` domain exists; for a global rule without `for`, such as `assert acyclic(r)`, the domain is the universal quantifiers its formula opens with, the same domain the SQL oracle counts as `entities_evaluated`) and up to $N$ negative models (`not Formula`) for every small scope $k = 2..\min(5, \text{solver scope})$, using blocking clauses over the observable projection only (Amendment 2). Worlds are taken round-robin across scopes, so every scope contributes.
     - **Oracle-checked mutation:** Mutates author positive scenarios (single field/relation edits) and compares the Back-end against the oracle on every mutant, whatever the oracle's verdict on it (a mutant is not required to fail).
   - **Overlapping subsets in a synthesized world.** One active root slot produces one entity. Its most specific memberships can include several sibling branches. For an overlap, the decoder builds a local binding to all those types. Both the SQL oracle and the external backend use this projection. The source name encodes the sorted set to distinguish worlds during deduplication. Ancestors follow the same projection rules as a project run. No relation supplies membership. The synthetic names are private to the replay and introduce no new fixture or extractor syntax.
   - **SMT ↔ SQL cross-check:** every Z3 world is first evaluated by the declarative SQL oracle (the rule's own `eval_declarative_rule` over the world projected into SQLite). It must `PASS` every positive world (with at least one tuple satisfying the guard) and `FAIL` every negative one. Any difference is a `SEMANTICS_MISMATCH` (Amendment 2): an internal `siv` error, never attributed to the Back-end.
   - **FP / FN Classification:** Comparing Front-end truth vs. Back-end verdict classifies discrepancies unambiguously:
     - Front-end `PASS` vs. Back-end `FAIL` → **False Positive (FP)**
     - Front-end `FAIL` vs. Back-end `PASS` → **False Negative (FN)**
   - `exact_static` Back-ends require **zero** discrepancies; `soundy_static` Back-ends fail L2 on any discrepancy in the **opposite** direction of their declared `error_direction` and report the measured rate in the expected direction alongside declared `blind_spots`.
3. **Tier 3 — Machine-Checked Formal Proof (Optional Upper Tier, `v2`):**
   - Authors may attach a formal equivalence proof (e.g., Lean 4 in `l2/formal/`). A future `siv certify --formal` will invoke the proof checker mechanically and verify zero `sorry`/extra axioms, certifying `formal_verified` without trusting the author. **Not implemented in `v1`:** the flag does not exist and `siv certify` certifies Tiers 1 and 2 only.

### 2. Extractor Certification (Mitigating the TCB)

- Every immediate directory under `l2/fixtures/` is a fixture with its own `expected.facts.jsonl`. Choose descriptive names. We recommend `small/` for quick human audit, `medium/` for realistic edge cases and `large/` for scale testing.
- At least one selected input file across the suite is required. Individual fixtures may select zero files. Across matching fixtures, demonstrate each declared output entity type and each relation at least once. Types listed in `reference_types` belong to other producers and must never be emitted here.
- Compare entities by ID and relations as a multiset, preserving endpoint order. Reject duplicate entity IDs within a fixture, including identical records and IDs shared across file scopes. Compare source paths and lines exactly. Resolve unambiguous relation abbreviations in the producer's schema. The first difference is deterministic regardless of record order.
- Extractors declaring `cache_scope = "per_file"` must also pass an automatic **incremental determinism test**: on a scratch copy of the fixture, a real input file is modified, re-extracted incrementally, and the result must match a full clean extraction; unmodified files must yield byte-identical records (Amendment 2).
- *(`v2`)* System Templates (not part of `v1`) will additionally run end-to-end integration fixtures exercising real Extractors + Binder + Rules together.

### Local documentation

Rule certification warns when a local `docs` file is absent relative to the package root. It ignores link fragments, makes no network requests and awards certification independently of these warnings.

### Guarantee Report L2 Tiers
`uncertified` · `empirical` (author scenarios) · `differential` · `formal_verified` · `declarative_exact` (intrinsic; see Amendment 1 for the order and for how tiers are earned).

## Consequences

### Positive
- Human reviewers audit crisp `.siv` `scenario` blocks instead of raw JSONL or hundreds of lines of Back-end code.
- Rules remain 100% stack-agnostic while TCB risk is mitigated directly on Extractors.
- Solver blocking clauses + oracle-verified mutations eliminate blind trust in author-written tests.

### Negative / Trade-offs
- Requires implementing scenario parsing/lowering in `.siv` and blocking-clause model enumeration in the Z3 adapter.

## Amendments (`v1`)

1. **Real Certification Tiers, Total Order, and Artifacts:**
   - **Tier order (explicit, never derived from declaration order):** `uncertified (0) < empirical (1) < differential (2) < formal_verified (3) < declarative_exact (4)`. `uncertified` is the floor: a programmatic or formal Back-end for which no valid certification exists. `declarative_exact` is *intrinsic*: the declarative compiler **is** the semantics of the rule, so declarative Back-ends need no artifact and are always `declarative_exact`. It sits at the top of the order only so that it is the neutral element of the minimum taken by the Verdict Aggregator (ADR-010): `min(declarative_exact, X) = X` for every custom Back-end tier `X`.
   - **How tiers are earned (`siv certify` on a ruleset package):** `differential` = the rule has a formal `.siv` oracle and at least one world (Z3 positive/negative model or oracle-verified mutant) was compared against the Back-end; `empirical` = author `.siv` scenarios ran against the Back-end (the only tier available to opaque rules); no evidence at all = `uncertified`. `formal_verified` is reserved for the Formal L2 Port (`v2`) and is never produced in `v1`.
   - **Artifact:** when the whole package certifies (exit `0`) and a custom Back-end certifies with at least one scenario or differential world, `siv certify` writes `<project>/.siv/cache/l2/<key>.json`, where `<project>` is the `--project` root (default: current directory) — the same project whose `siv run` reports the tier. The write is atomic (temp file + rename). When certification fails, any artifact stored under the Back-end's current key is revoked (deleted), so a regression cannot keep a stale tier. Capture the keys before running Z3. A technical abort during analysis or evaluation, including an inconclusive consistency check, revokes these same keys before exit 3. Testing a package with `siv test` never changes its certificates.
   - **Key.** SIV hashes the canonical JSON of these inputs with SHA-256 and uses the lowercase hex digest as the key.
     - `format_version`, `siv_version` and `lock_digest` identify the artifact contract, SIV release and compiled workspace dependency lock.
     - `rule`, `rule_kind`, `backend_id` and `backend_fingerprint` identify the rule and executable. The fingerprint includes the Back-end package and manifest-referenced files using the same exclusions as the extractor cache (ADR-012).
     - `rule_digest` covers the formal rule's metamodels, quantifier variables, prohibition status, lowered formula and guard, or the opaque rule's metamodels. `schema_digest` covers the declared metamodels including enum variants, entity fields and optionality, subsets and relations. These digests ignore source spans. Resolved `params` bind the artifact to the actual parameter values.
     - `evidence.scenario_digest` covers the package's complete author suite. SIV captures files once before testing, then parses those same bytes. The digest includes the presence of `l2/scenarios/` (even empty) and each directly contained `.siv` file in `l2/{positive,negative,mutants,scenarios}/` in deterministic bucket and filename order. It covers bucket, filename and contents including expectations and source lines. Checkout paths, timestamps, READMEs and generated reports are irrelevant.
     - `evidence.solver_scope` and `evidence.models_per_polarity` record the requested scope and synthesis budget. The CLI uses six models per polarity. Runtime can check this identity without launching Z3. The artifact records the requested evidence policy, not the installed solver binary or a log of generated worlds.
   - **Artifact JSON.** `{"format_version": 7, "key": "<sha256>", "tier": "empirical|differential|formal_verified", "inputs": { ...the fields above... }}`. No timestamps.
   - **Compatibility.** Versions 7 and 8 supersede versions 5 and 6. Version 8 keeps the Apple Silicon interpreter separate. Re-run the whole package certification after upgrading. Changing the suite invalidates the tier immediately, even before recertification. An artifact at a different key can remain on disk and is only applicable if all original inputs return. Failed certification revokes the current key.
   - **`siv run` never trusts a tier it did not re-derive:** it recomputes the key from the current Back-end package, rule, suite and policy, loads only `<key>.json`, and requires `key`, `inputs` (field by field) and `format_version` to match and `tier` to be a certifiable tier. Absent → `uncertified`. Corrupt, tampered, or unreadable → `uncertified` plus a `warning:` on stderr (the report on stdout stays valid JSON).

2. **L2 Differential Hardening (`siv certify` on rulesets and extractors):**
   - **Non-vacuous, observably distinct worlds (`analyzer.rs::synthesize_models`):** a positive world must satisfy every rule and exercise each ordinary selection (`exists for-vars: when`, or a non-empty `for` domain without guard). A prohibition passes when its selection is empty, including in an empty world. A negative world for a prohibition must contain a matching tuple. Blocking clauses range over the **observable projection** — the membership of every `(type, slot)`, binary relations between live slots, and presence/value of the fields of live slots — never over constants of non-live slots, which Z3 assigns arbitrarily and which no Back-end can see. Live slots of each root entity type form a prefix (`in_T_{i+1} => in_T_i`), which only removes relabelings of the same world. `differential_worlds_tested` counts distinct worlds: a world identical (as facts) to an earlier Z3 world or mutant is dropped and never counted twice.
   - **Scopes `2..=5`:** differential worlds are synthesized at every scope `k` in `2..=min(5, solver scope)` (the CLI default scope `6` therefore yields `2..=5`), `N` per polarity in total, drawn round-robin across scopes. Sources are labeled `z3:positive@<k>#<i>` / `z3:negative@<k>#<i>`.
   - **Guard exercise is measured, not assumed:** `positive_worlds_exercising_guard` counts positive worlds on which the SQL oracle's coverage (`entities_evaluated`: tuples of the `for` domain satisfying `when`) is positive. For prohibitions the expected count is zero. For ordinary rules it equals `positive_worlds_tested` unless a `SEMANTICS_MISMATCH` was reported.
   - **`SEMANTICS_MISMATCH`:** raised when the SQL oracle contradicts the Z3 encoding on a synthesized world (positive world not `PASS`, ordinary positive world with zero guard coverage, negative world not `FAIL`). It is reported as a discrepancy of kind `SEMANTICS_MISMATCH` carrying the reason, the lowered rule and the world facts (JSONL); counted in `semantics_mismatches`; it moves none of FP/FN/ERR; the world is neither compared against the Back-end nor counted as tested; and it **fails certification** (and so earns no artifact). The cross-check also runs for rules with no custom Back-end (their `declarative:<rule>` summary reports the Z3 world counts and any mismatch), because their `declarative_exact` tier rests on the same agreement between SQL and SMT.
   - **Per-rule Tier 1 expectations:** each Back-end is compared with the declarative oracle's verdict for *its own rule* on the scenario facts. The package-level `expect` is still checked for the oracle itself (`scenarios[].passed`). Opaque rules have no oracle, so the package-level `expect` is used only where it determines their verdict: `expect pass`, or `expect fail` when no formal rule fails the scenario and the package has a single opaque rule. Scenarios without an individual expectation still run to detect technical errors. A failure already explained by the declarative oracle gives no evidence for the opaque Back-end and the comparison counts towards `scenarios_skipped`.
   - **Sample cap:** at most 10 samples (`MAX_DISCREPANCY_SAMPLES`) of Back-end discrepancies, from Tier 1 and Tier 2 together, and separately at most 10 `SEMANTICS_MISMATCH` samples are reported; the counters (`false_positives`, `false_negatives`, `technical_errors`, `semantics_mismatches`) always count everything.
   - **Extractor incremental determinism (`per_file`):** on a scratch copy of the fixture with the most input files (the original fixture is never touched): (1) two clean (`--no-cache`) extractions of identical input yield identical *full* records (id, type, attributes, `source_file`, `line`, per scope); (2) a cached cold run equals the clean run and an immediate cached rerun re-extracts nothing and changes nothing; (3) for up to three files (first, middle, last) a trailing newline is appended to that file only, the incremental run must re-extract exactly that scope, equal a clean extraction of the modified input, and leave every unmodified file's records byte-identical (the modified file's records may differ). Extraction failures on the scratch copy fail the check. The result is reported as `incremental_determinism_passed` with an explanatory `incremental_determinism_detail`.
   - **Report surface (`siv certify --format json`):** per Back-end summary, new fields `scenarios_skipped`, `positive_worlds_tested`, `positive_worlds_exercising_guard`, `negative_worlds_tested`, `semantics_mismatches`; new discrepancy kind `SEMANTICS_MISMATCH`; extractor report field `incremental_determinism_detail`.

### Opaque evidence and extractor targets

Every opaque rule needs an executable backend. Each such backend must run at least one applicable scenario. Missing backends appear in `opaque_without_backend`. A declarative manifest cannot supply evidence for an opaque rule. With no applicable evidence, certification fails and the CLI revokes any existing artifact for the tested backend key.

When the declarative rules pass and a single opaque rule can explain an expected failure, its backend supplies the observed package verdict. Each backend still has to satisfy its own expectation. With multiple possible opaque causes and a passing declarative oracle, only a failing opaque Back-end witnesses the expected violation.

An expected violation never terminates the scenario early. An evaluation error in another rule blocks certification regardless of declaration order. Every executable Back-end needs at least one credited scenario or differential comparison.

An extractor relation with a nonempty array of destinations represents one unary edge per destination. L2 checks each known endpoint against the declared parameter type, as in the runtime projection.

### Evidence from shared author scenarios

`siv --format json certify <ruleset>` reports `scenarios[].observations` for each completed execution. Each observation identifies the rule and backend, the actual status, the number of findings, the evaluation count where available and its `coverage_kind`. An unknown count stays null. A global check can have a meaningful result without a subject count.

Consider two rules requiring positive values for `v` and `w`. An example with `v = 1` and `w = -1` satisfies the first rule and violates the second. Both outcomes accompany the package failure. The measurements come from the existing evaluation of the example. A backend that never executed contributes no observation. Solver-generated worlds have separate counts.

Observations describe what happened. Only the author can specify what should have happened for each rule. In particular, a package-wide `expect fail` alone cannot establish that a particular rule fired on its intended subject. This report field leaves certification eligibility and stored artifact identity unchanged. Older reports have no such observations.

## Shared author scenarios

Packages migrate as a unit by placing [scenarios with named expectations](../spec/siv-language.md) in `l2/scenarios/`. The shared suite must demonstrate both passing and failing outcomes for every rule. Subject rules also need a nonempty passing selection, except explicit prohibitions. Only an author assertion supplies credit. Unlisted successes and generated worlds do not meet this requirement. Every unexpected failure or technical error blocks the suite.

`scenarios[].expected_rules` records the author assertions, including the expansion of `expect pass` to all rules. The package verdict can agree while individual observations disagree. Check `scenarios[].passed` for the combined result. `missing_expectations` identifies rules without sufficient witnesses. Legacy directories keep their existing interpretation during the migration.

The declarative oracle checks the same expectations as the attached backend. For a mixed example, the backend's mutation seeds come from examples expecting PASS for its own rule. Governance protects the shared files and replays the original assertions along with the original facts.
