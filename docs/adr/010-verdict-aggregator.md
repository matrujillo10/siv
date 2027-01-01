# ADR-010: `Verdict Aggregator` (Consolidation, Coverage Gaps, and Disagreements)

- **Status:** Accepted
- **Date:** 2026-12-15

## Context

A single invariant in `siv` may be backed by zero, one, or multiple Back-ends across different verification regimes (`exact_static`, `soundy_static`, `dynamic`, `live`). The `Verdict Aggregator` must consolidate per-Back-end results into an unambiguous invariant status, distinguish intentional skips from missing test coverage, surface technical check failures cleanly for debugging, and flag disagreements between regimes.

## Decision

### 1. Five Per-Back-end Statuses

Every Back-end evaluation produces one of five statuses:
- **`PASS`:** Evaluated cleanly with zero violations outside configured tolerance/exceptions.
- **`FAIL`:** Found at least one actionable violation outside tolerance/exceptions.
- **`ERROR`:** Technical failure of the Back-end itself (never masked as `PASS`). Must always emit structured debug context: error kind (`timeout` | `crash` | `invalid_output` | `data_quality` | `integer_overflow`), elapsed time vs. configured `timeout_ms`, Back-end ID, and bounded `stderr` excerpt.
- **`NO_EVIDENCE`:** Verification was requested, but evidence is absent—either a dynamic Back-end failed its **coverage obligation** (e.g., an endpoint had zero test runs) or a declared invariant has no configured Back-end yet.
- **`SKIPPED`:** Intentionally omitted by the invocation (e.g., a regime or Back-end excluded by the invocation; `siv run --static` is the default in `v1` and skips nothing).

### 2. Fail-Closed Consolidation per Invariant

Given all Back-end statuses for an invariant:
1. Any **`FAIL`** → invariant verdict is **`FAIL`**.
2. Else any **`ERROR`** → invariant verdict is **`ERROR`**.
3. Else any active dynamic Back-end reporting **`NO_EVIDENCE`** (missed coverage obligation) → invariant verdict is **`NO_EVIDENCE`** and **blocks the gate** (non-zero exit code), ensuring deleting or omitting tests can never produce a green CI run.
4. Else if the invariant has **zero Back-ends configured** → reported as **`NO_EVIDENCE`** in the Guarantee Report (non-blocking by default, **blocking** for active `opaque` rules, see Amendment 2).
5. Else at least one **`PASS`** (with any remaining Back-ends `PASS` or `SKIPPED`) → invariant verdict is **`PASS`**, while the Guarantee Report explicitly records which regimes ran and which were `SKIPPED`.

### 3. Cross-Regime Disagreement Detection

Whenever two Back-ends of different regimes run on the same invariant in the same run and disagree, the Aggregator preserves the fail-closed **`FAIL`** verdict and emits an explicit disagreement record:
- **`static = PASS` & `dynamic = FAIL`:** flagged as `static_blind_spot` (direct signal of a static false negative or agent reward hacking, actionable as a new L2 `mutant` case).
- **`static = FAIL` & `dynamic = PASS`:** flagged as `possible_static_fp_or_unexercised_branch` for human triage.

### 4. Current run report schema (version 3)

Version 3 supersedes the version 2 report described in amendments 7–9. The CLI includes `schema_version`, `status`, `exit_code` and `build.version` in run JSON. It includes `build.revision` when the build can identify the source revision.

- A `completed` run carries the Guarantee Report fields at the top level. This includes runs with failures. The `errors` field remains a numeric count.
- An `aborted` run has no verdicts. It reports the failing `phase`, a `message` and `diagnostics[]` with a message and an extractor alias where available.

In a combined governance run the candidate run appears under `validation`. Saved governance reports and baseline files retain their own schema versions.

## Consequences

### Positive
- Prevents silent false greens from crashed checks, timeouts, or deleted integration tests.
- Cleanly separates fast local `--static` loops (`SKIPPED`) from broken CI coverage (`NO_EVIDENCE`).
- Turns static-vs-dynamic disagreements into structured feedback that hardens L2 over time.

### Negative / Trade-offs
- Enforcing `NO_EVIDENCE` on dynamic coverage obligations requires teams to keep integration tests aligned with newly added routes/operations (intentional by design).

## Amendments (`v1`)

1. **Explicit Verdict vs. Exit-Code Precedence:**
   - **Per-invariant consolidation:** `FAIL > ERROR > NO_EVIDENCE > PASS > SKIPPED` (a proven violation from one Back-end is never masked if another Back-end errors).
   - **Process exit code:** `ERROR (3) > FAIL (1) > NO_EVIDENCE (2) > PASS (0)` (matching `crates/siv-runner/src/aggregator.rs`: an incomplete/broken run alerts CI with exit `3` even if another rule already reported `FAIL`, and concrete violations take precedence over missing evidence).
2. **Static Coverage Visibility & Opaque Rules:**
   - Every invariant verdict records `entities_evaluated`. Show a count of zero explicitly when a rule passes on an empty domain. The count never overrides the formula, including when a rule requires existence. Invalid relation endpoints abort projection before aggregation (exit `3` in every mode). Legacy `dangling_endpoints` and `blocking_dangling_endpoints` fields remain readable in older reports.
   - Active `opaque` rules with zero configured Back-ends report **blocking `NO_EVIDENCE`** (exit `2`) rather than a silent pass: an opaque rule is excluded from L1 and has no declarative semantics, so without a Back-end nothing evaluates it. Formal rules always have the declarative Back-end and are unaffected.
   - Failing to prepare a Back-end's input (e.g., the least-privilege projection) is a technical `ERROR` verdict for that rule (exit `3`), never a silently dropped Back-end — otherwise an opaque rule's only Back-end could vanish and leave it unevaluated.
3. **Real L2 Certification Tiers:** `siv run` never fabricates `L2Tier` constants; it reads certification artifacts from `.siv/cache/l2/<sha256>.json` (reporting `uncertified` when absent), and the Aggregator consolidates multiple Back-ends by taking the **minimum** tier rather than the first.
   - **Order:** `uncertified < empirical < differential < formal_verified < declarative_exact` (explicit rank, ADR-007 Amendment 1). `declarative_exact` is the neutral element of the minimum, so a formal rule with the declarative Back-end plus a custom Back-end reports the custom Back-end's tier.
   - **Tier per Back-end:** `declarative` Back-ends are intrinsically `declarative_exact` (no artifact). Programmatic/formal Back-ends take the tier of a valid artifact keyed on their current package + rule + parameters, else `uncertified` (ADR-007 Amendment 1 specifies the key and the artifact schema).
   - **Aggregation:** `InvariantVerdict.l2_tier` is the minimum over the invariant's non-`SKIPPED` Back-ends (including `ERROR`/`FAIL` ones — a rule is only as strongly certified as its weakest evidence); `null`/`none` when no Back-end ran. Reports (human `L2: <tier>` and JSON `l2_tier`) show `uncertified` honestly.
4. **Projection Data-Quality Errors & Report Diagnostics:** When strict projection detects missing required attributes or invalid runtime types, affected rules receive a synthetic Back-end verdict with `backend_id = "projection:<rule>"` and `ErrorKind::DataQuality` (grouped by `(canonical_type, field)` with bounded examples) so unaffected rules still evaluate normally. Data-quality issues on metamodels with no active rules are emitted in `GuaranteeReport.data_quality_unattributed`, counted in `GuaranteeReport.errors` (which sums both rule-level `ERROR` verdicts and unattributed data-quality groups), and fail closed with exit `3` after printing the full report.
5. **Dynamic Regime & Disagreements (`v2`):** Cross-regime disagreement reporting activates in `v2` alongside ADR-006.
6. **Integer Overflow (`integer_overflow`):** Apply [ADR-005 amendment 8](005-backend-runner.md) before aggregating. A decisive witness, counterexample or boolean operand can settle a rule despite overflow in another term. When a required result remains undecided after the retry, return `ERROR` with `ErrorKind::IntegerOverflow` and label the first overflow observed in the initial query. A retry may mask that operation and still leave another expression undecided. Unrelated rules continue. An undecidable supplemental count alone yields unknown coverage. Report a binder-filter overflow only if the filter still cannot decide membership for that entity. Route it through the data-quality path of amendment 4 (group `field` = `binder filter <binding>`, `expected_ty` = `exact i64 arithmetic`), so it surfaces as `ERROR` on affected rules or, when no active rule covers it, in `data_quality_unattributed` with exit `3`.
7. **`BASELINED` and stale baseline entries (ADR-013):** `BASELINED` is a sixth status that only a consolidated invariant can have; no Back-end reports it. It is applied after the five-status consolidation above, once every finding carries its fingerprint and the rule's committed baseline (`siv/baselines/<rule>.json`) is known:
   - **Matching.** Findings of one rule are de-duplicated by fingerprint. A finding whose fingerprint is in the baseline moves from `findings` to `baselined_findings`; the others stay in `findings` and keep the rule `FAIL`. Exceptions are applied before (an exempt tuple is no finding, so it is never matched against a baseline).
   - **`BASELINED`.** A rule that would be `FAIL` becomes `BASELINED` only if every Back-end that reported `FAIL` reported at least one finding and every one of its findings is baselined. It is non-blocking (exit `0`) and stays in the report with its findings. It never masks another Back-end: if a Back-end of the rule `ERROR`ed the rule is `ERROR`, if one reported a blocking `NO_EVIDENCE` it is blocking `NO_EVIDENCE`. Precedence per invariant is now `FAIL > ERROR > blocking NO_EVIDENCE > BASELINED > non-blocking NO_EVIDENCE > PASS > SKIPPED`. The exit code precedence is unchanged (`ERROR (3) > FAIL (1) > NO_EVIDENCE (2) > PASS / BASELINED (0)`).
   - **Stale entries.** A baseline entry whose fingerprint no longer occurs among raw violations is `stale`. An exempted violation still witnesses a retained entry (ADR-013). Staleness requires a **conclusive** evaluation in this run. At least one Back-end evaluated the rule, each returned `PASS` or `FAIL` with findings for every failure, and the consolidated status before baseline matching is `PASS` or `FAIL`. For an inconclusive evaluation, the report lists rules with unmatched exceptions in `undetermined_exception_rules` and preserves the underlying verdict. A rule in `ERROR`, `NO_EVIDENCE` or `SKIPPED` never makes entries stale and is not touched by `siv baseline freeze|prune`. A conclusive rule with stale entries turns `PASS` / `BASELINED` into `FAIL` (exit `1`) unless `siv run --allow-stale`. The entries are listed in `stale_baseline_entries` either way.
   - **Params & `v1`→`v2` transition.** A baseline header records `params_hash` as audit metadata only; `v2` violation fingerprints depend solely on `(rule_name, tuple)` (ADR-013). If the rule now resolves to other parameters, pre-existing violations on the same `(rule_name, tuple)` still match as `BASELINED`, newly caught tuples fail as `FAIL`, resolved entries become `stale`, and `siv run` emits a warning in `baseline_warnings` (and on stderr) naming `siv baseline prune --rule <name>` to refresh the header (this parameter-change waiver policy is distinct from `v1`→`v2` format conversion). Legacy `schema_version = 1` baselines are accepted on read when non-empty and homogeneous under one of the two historical `v1` preimages (parameterized `main` `v1` or interim unparameterized `v1`; empty, mixed, or unknown `v1` files fail closed with exit `3`), emit a migration warning in `baseline_warnings` pointing to `siv baseline migrate --rule <name>`, and match findings by canonical `v2` `(rule_name, tuple)` identity until converted. SIV preserves inactive baselines without applying them and reports a warning in `baseline_warnings` and on stderr. See ADR-013 for explicit retirement.
   - **Report.** `GuaranteeReport.schema_version` is `2`. `InvariantVerdict` gains `baselined_findings` and `stale_baseline_entries` (omitted when empty); `GuaranteeReport` gains the counts `baselined` (rules with status `BASELINED`), `baselined_findings` and `stale_baseline_entries`; `Finding` gains `tuple` (omitted when empty) and `fingerprint`.
8. **Full Guarantee Report (milestone 5):** the report states what each verdict rests on and what it does not cover. Distinguish current observations from reused evidence. Report missing checks explicitly.
   - **`l1` (L1 consistency).** `siv run`, `siv run --govern` and `siv govern evaluate` require consistency of the merged policy under the configured scope and timeout. L1 reports `pass`, `fail` (exit 1) or `error` (exit 3), with scope, rules checked and any findings. Baseline freeze and prune require a successful L1 assessment. An application violation can still be baselined. The reference verifier and older data without L1 evidence retain `not_run`.
   - **Decision to require L1.** The original opt-in split left consistency to the authoring command because Z3 is an extra dependency and changing application facts cannot change the logical model. That split lets a CI job or a baseline writer accept two incompatible rules if there are no matching subjects. For example, no item can have both `v > 5` and `v < 3`, yet both rules pass over an empty set. A project exception cannot repair that contradiction. Require a consistent composition even on empty inputs. Keep the advisory redundancy sweep in `siv check` and `siv certify`. The separate `siv govern evaluate` comparison keeps its explicit `--l1` option. Comparison alone does not authorize a baseline write.
   - **Local reuse.** Cache one success digest in the disposable fact store. Its inputs are the active declarative formulas and parameters, metamodel schemas, logical bindings, SIV version, analysis generation, solver path and bytes, scope and per-query timeout. Bump the analysis generation when the encoding or obligations change. This saves repeated Z3 work on fact-only edits. A failure or inconclusive result never populates it. The cache assumes trusted local storage and a standalone solver. A wrapper can depend on other programs or mutable inputs that are invisible to the key. Use `siv run --no-cache` for independent verification. Governed comparisons use isolated stores.
   - **Evidence source.** A cached consistency pass has `l1.cache_hit = true` in JSON, `l1.cacheHit = true` in SARIF and a `(cached)` suffix in the human report, even without profiling. A false flag means no cached result was used. Consult `status` to distinguish a result from an unavailable or failed check. Earlier reports without this field do not establish provenance.
   - **`entities_evaluated`** retains the count from amendment 2. The accompanying `coverage_kind` distinguishes entities, ordered tuples, existential witnesses, witness tuples, global expressions with no applicable count and unknown measurements. The human report labels the unit. Zero, unknown and inapplicable counts are distinct measurements. Extractor `targets` report input selection separately from rule coverage (ADR-012 amendment 14).
   - **Per-Back-end detail.** `InvariantVerdict.backends[]` (`backend_id`, `regime`, `l2_tier`, `status`, `entities_evaluated`, `blind_spots`) lists every Back-end that produced a result, so the real L2 tier of each Back-end is visible next to the minimum (`l2_tier`, amendment 3). Omitted when none ran.
   - **Opaque rules.** `InvariantVerdict.opaque` marks them (the top-level `opaque_rules` list is unchanged). An opaque rule with no Back-end has `status = NO_EVIDENCE`, `blocking_no_evidence = true` and no `backends`; with Back-ends, `backends` and their tiers are its only evidence. The human report prints `[opaque]` and says which of the two applies.
   - **Extractors and blind spots.** `GuaranteeReport.extractors[]` has one entry per extractor that ran (`name` = key in `siv/runtime.toml`, `package`, `version`, `entities` and `relations` in the Fact Store used by the run, and the manifest `blind_spots`, ADR-012). `InvariantVerdict.extractors[]` names the extractors that can affect the rule: those that emitted (or declare in `schema.siv`) a type belonging to a metamodel the rule ranges over, following the same Binder mapping the projector uses. It is an over-approximation by design (it can name an extractor whose facts the rule never reads, never hide one that could matter). Back-end blind spots stay in `InvariantVerdict.blind_spots` and `backends[].blind_spots`. The human report ends with a `Blind spots` section grouped by extractor (with the rules each affects) and by Back-end.
   - Schema: these additions are optional-on-read (`l1` defaults to `not_run`, `extractors` to `[]`); the version is `2` because of `BASELINED` (amendment 7).
9. **Unbound raw relations.** A producer can emit more relations than a project consumes. After schema validation and canonicalization (ADR-012 amendment 9), `GuaranteeReport.unbound_relations` lists unused relations by canonical name, sorted by name. Each entry gives `relation`, the number of unused `facts`, and the first `source_file` and `line`. It can include a `suggestion` for a similar binding or declared relation. Entries with suggestions appear as `[UNBOUND RELATION]` in human output and as SARIF warnings with `properties.kind = "unbound_relation"`. Other entries appear only in JSON. The field is omitted when empty. An unused output alone does not change a verdict or exit code.

### Validation of producer bindings

For example, a rule forbids edges of type `M.W.has_cc`. The only configured source declares `toy.W.has_c`. Removing the mapping between those names leaves no way for the rule to observe a violation. Preflight rejects that configuration with exit 3, names the required relation and issues no rule verdicts. A correctly supplied relation with zero edges remains valid, including for prohibitions. The check concerns the mapping, independent of the number of facts.

The check follows the inputs of active declarative rules through predicates, quantifiers, guards, aggregates, `reaches` and its `avoiding` subsets. A valid supply path starts from an active extractor or an explicitly configured ingest source. Its schema may supply the input directly or through bindings. Opaque rule scopes describe what the backend can access, so they do not define mandatory inputs for this check.
