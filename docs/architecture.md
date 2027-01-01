# `siv` Core Architecture

This document maps the internal components of **`siv` Core** (Open Source: local, CI, and package authoring), their contracts, consistency levels, verification regimes, and rollout waves (`v0` → `v1` → `v2`).

All layers depend downward on **Layer 0 (`siv-ir`)** with no circular dependencies between engines.

---

## 1. Component Map

```mermaid
flowchart TD
    CLI["CLI / Orchestrator"]

    subgraph C1["Layer 1 - Artifacts & Certification"]
        PKG["Package Resolver & Loader"]
        L2C["L2 Certifier"]
    end

    subgraph C2["Layer 2 - Core Engines"]
        ML1["Composer & L1 Engine (Merger, Analyzer)"]
        MREC["Evidence Collector (Extractors, Fact Store)"]
        MEVAL["Evaluator & Tolerance (Runner, Baselines, Aggregator)"]
        MGOV["Governance & Meta-Rules (Approvals, Gate Telemetry)"]
    end

    subgraph C3["Layer 3 - Projections"]
        RPROJ["rules.siv.md Projector"]
        GREP["Guarantee Report Generator"]
    end

    subgraph EXT["Extension Ports (Plugins)"]
        P_L2["Future: Formal L2 Verifiers"]
        P_SOL["Port: L1 Solver"]
        P_EXT["Extractors and future probes"]
        P_BE["Port: Rule Back-ends"]
    end

    CLI --> PKG
    CLI --> MREC
    CLI --> MGOV

    PKG --> L2C
    PKG --> ML1
    MREC --> MEVAL

    ML1 --> RPROJ
    ML1 --> GREP
    MEVAL --> GREP
    MGOV --> GREP

    L2C -.-> P_L2
    ML1 -.-> P_SOL
    MREC -.-> P_EXT
    MEVAL -.-> P_BE
```

---

## 2. Layers & Responsibilities

### Layer 0 — Common Contracts (`siv-ir`)
The shared intermediate representation spoken by every component:
- **Metamodel IR:** typed entities, attributes, relations, and subsets.
- **Rule Front-end IR:** formally analyzable invariant, parameters, and link to self-contained docs (verification `regime` and `blind_spots` are declared per Back-end in `backend.toml`).
- **Binder IR:** intensional class and relation mappings (`bind` / `bind relation`), imported presets, explicit named `override`s, and `unclassified` entity policy (kept separate from `ruleset` and `exceptions`).
- **Facts** carry an explicit schema, source information and typed relations. A temporal producer can supply two snapshots and explicit matches. Dynamic runtime events are planned for v2.
- **Verdict & Guarantee IR:** 5 per-Back-end statuses (`PASS`, `FAIL`, `ERROR` with structured debug context, `NO_EVIDENCE`, `SKIPPED`) plus the consolidated `BASELINED` (all violations recorded in a committed baseline, non-blocking), location, actionable reason, regime, L2 tier, cross-regime disagreements, and opaque/blind-spot summary.

### Layer 1 — Artifacts & Certification
- **Package Resolver & Loader**: resolves versioned kind-encoded packages (`siv.{ruleset,extractor,preset}.toml`) with OSS provenance from `siv/deps.toml`, strictly separated from project-local runtime config (`siv/runtime.toml`).
- **L2 Certifier**: certifies fidelity across two targets:
  - *Rules:* explicit scenarios for each rule. Declarative rules use the built-in evaluator (`declarative_exact`) and undergo SMT/SQL agreement checks. Opaque rules may use executable backends, each eligible for `empirical` certification.
  - *Extractors:* named fixtures covering every output type and relation, plus determinism tests.

### Layer 2 — Core Engines
- **Composer & L1 Engine**:
  - *Model Merger:* 4-step deterministic pipeline (strict Binder flattening without implicit precedence, inclusion-based metamodel fusion, parameter/predicate inlining, and resolution of runtime exception scopes).
  - **L1 analysis** checks the composed rule set at a bounded scope in Z3. `siv run` reuses successful consistency results while the logical inputs, solver and scope remain identical. Use `siv check` to include redundancy analysis. These checks answer different questions.
    1. **Global satisfiability:** minimized conflicting core via `:named` unsat cores (`smt.core.minimize`), reported together with the scope it holds within (`FAIL`).
    2. **Redundancy:** rules already implied by the remaining rules that disallow baselines (`WARN`, `FAIL` under `--strict`).
    3. **Non-vacuity** detects impossible rules, quantified types, bound classes and `when` guards (`FAIL`). Runtime exceptions cannot resolve policy conflicts.
    4. **Witness and counterexample synthesis** provides bounded examples for the internal agreement check between SMT and SQL.
    5. **Derived obligations (`siv check --can-exist`):** tests whether a desired architectural scenario is permitted or blocked by the combined rule set.
  - *Semantic Diff Engine (`v2`):* compares two rule-set versions ($R_{old}$ vs. $R_{new}$) via the L1 Solver to classify changes (stronger, weaker, equivalent, incomparable) and show concrete flipping examples.
- **Evidence Collector**:
  - *Extractor Host & Incremental Fact Store:* embeds **no** language parsers inside `siv` Core; stores manual `siv ingest` facts in `.siv/data/ingest.db` and automatic extractor output in the disposable SQLite cache `.siv/cache/facts.db` with scope-keyed identity `(extractor_id, scope_key, id)` and explicit `per_file` | `per_target` cache granularity.
  - *Dynamic Probe Host (`v2`):* wraps the project's test command with `SIV_EVENTS_OUT` (`[probes.dynamic]` in `siv/runtime.toml`), ingests ephemeral per-run `Event IR` into SQLite, and enforces static-vs-dynamic **coverage obligations** (unexercised entities report `NO_EVIDENCE`, never `PASS`).
- **Evaluator & Tolerance Engine**:
  - **Backends** receive the fields and relations in scope for their rule. SIV evaluates declarative invariants in SQLite. Opaque rules can use a programmatic WASM/WASI module or a formal subprocess. Both must close their output with a `done` record. The author remains responsible for a native tool’s assumptions and external inputs.
  - **Exceptions and baselines** apply to raw findings, including reused results. A rule author must permit baselining. A measured limit can keep accepted debt from growing. A separate temporal rule checks progress relative to a PR base.
  - *Verdict Aggregator:* fail-closed consolidation across the 5 statuses (`FAIL > ERROR` per invariant; `ERROR > FAIL` on process exit code), real L2 certification tiers, and (`v2`) cross-regime disagreement flagging (`static_blind_spot` vs. `possible_static_fp_or_unexercised_branch`).
- **Governance & Meta-Rules Engine (`v1`; gate telemetry `v2`):**
  - Enforces rules *about* the rules (requiring human sign-off to relax gates/baselines or add binder exclusions; flagging stale exceptions); (`v2`) tracks gate telemetry.

### Layer 3 — Entry Point & Projections
- **CLI** loads projects, runs checks and reports the outcome. See the [command reference](reference/cli.md) for the supported commands, output formats, exit codes and migration table.
- **`rules.siv.md` Projector:** compiles active Front-ends + resolved Binder names + active exceptions into agent-ready instructions at the repository root, linked to each check's self-contained docs.
- **Guarantee Report Generator:** renders human- and machine-readable coverage, L1 status, L2 tier, disagreements, opaque rules, and declared blind spots.

---

## 3. Consistency Levels & Verification Regimes

### Consistency Levels

The level labels describe checks. The layer numbers in the component map describe where code lives inside SIV.

In the Python profile example, the users service imports the sites service and issues its own SQL query. The policy permits service-to-service imports, but queries belong in a database package. From `examples/python-layers`, the following checks examine different parts of that design.

| Level | Scope | Python example |
|---|---|---|
| **L0 — Intrinsic consistency** | Rules within one package, before binding. | `siv --project policy check --strict` checks the two rules. They can coexist because the users service may import its own database helper. |
| **L1 — Composed consistency** | The project's active rules after binding and composition. | `siv check --strict` includes the mappings from `py.Query` and `py.Dependency` to the Layers model. The configured rules remain consistent. |
| **L2 — Fidelity** | Evidence for each rule implementation or extractor. | `siv certify policy` reports both rules as `declarative_exact`. The separate `siv certify extractor` check certifies the import and query fixture. |

**Reading the results.** With SIV 0.1.1 and Z3 5.5.0, L0 and L1 passed at scope 6. This bounds the solver's model. The original application had 14 extracted entities. Running `siv run` reported L1 passing and `arch.queries_in_db` failing at `app/users/service.py:5`. After the service delegated to `find_user()`, both rules passed with the same L1 result.

**Author feedback.** From `examples/python-layers`, run `siv test policy --rule arch.queries_in_db`. The focused test checks the allowed database query and rejected service query. Use `siv test policy` to include imports. Neither test issues or revokes a certificate.

**Extractor evidence.** The `import-query` fixture checks one dependency and one query. In a scratch copy, change the expected query layer from `"db"` to `"service"` and run `siv certify extractor`. The diagnostic names the affected entity and its `layer` attribute even though the entity counts agree.

### Verification Regimes

This release checks static models, including changes between two static snapshots. Dynamic probes and live analysis are future directions.

| Regime | Guarantee Offered | Typical Domain |
|---|---|---|
| **`exact_static`** | Exact over the facts and model in scope. The producer owns coverage and fidelity, and the project owns its bindings. | DB schemas, topologies, IaC, deployment manifests, registries |
| **`soundy_static`** | Mostly sound with explicitly declared unsafe assumptions & blind spots | Static analysis of general-purpose application code |
| **`dynamic`** (planned) | Check observed behavior in test runs with explicit coverage obligations | Query counts in tests, transaction atomicity |
| **`live`** (planned) | Check deployed state over an observation window | Infrastructure drift, promotion gates |

---

## 4. Three Distinct Roles of Formal Tools in `siv`

Formal methods (SMT/SAT solvers, model checkers, proof assistants like Lean) can plug into three separate places without conflating them:

| Place | What It Analyzes | Trigger | Output |
|---|---|---|---|
| **1. L0 / L1 solver** | Package rules (L0) or composed rules and bindings (L1) | `siv check`, `siv certify` and the consistency stage of `siv run` | Bounded consistency and applicable diagnostics |
| **2. L2 agreement check** | Bounded worlds for a declarative rule | Package certification with `siv certify` | Agreement between Z3 and SQLite on the generated worlds. Opaque rules rely on author scenarios. A proof verifier is a v2 proposal. |
| **3. Formal backend** | An opaque rule over facts from a specific project | `siv run` | A reported verdict with optional counterexample trace. A technical failure is an error. |

---

## 5. Phased Scope (`v0` → `v1` → `v2`)

See [docs/roadmap.md](roadmap.md) for the detailed `v1` → `v2` roadmap.

Legend: **`[x]` Built** · **`[~]` Partial** · **`[ ]` Pending**

### `v0` — Core Viable Engine (Internal Prototype)
*Capability unlocked: define/import rules, bind globally without agent blind spots, verify composed L0/L1, run cross-layer static checks with declarative SQLite & sandboxed WASM Back-ends, certify rules/extractors with L2, and emit `rules.siv.md`.*

- [x] `siv-ir` + `.siv` lexer, parser, typechecker, and lowerer (`crates/siv-ir`, `crates/siv-lang`)
- [x] Package Resolver & Loader (`siv.<kind>.toml`, `siv/deps.toml`, `siv/runtime.toml`, bundled/standalone/local extractors + `subdir`, hardened Git URL fetch: `--`, URL-hash cache key, canonicalized `subdir`)
- [x] Model Merger + L0/L1 Analyzer (all 5 Z3 queries incl. `--can-exist`, `crates/siv-solver`)
- [x] SQLite Incremental Fact Store (`per_file` | `per_target`, `file_patterns` filtering) + `siv ingest` / CLI Extractor Host (`crates/siv-store`)
- [x] Back-end Runner (declarative SQLite with seeded recursive-CTE `reaches`, Tarjan-SCC `acyclic`, and `mm_rels`-driven `exists` + sandboxed WASM/WASI via `wasmtime` + formal subprocess, `crates/siv-runner`; the whole `siv run` pipeline — load, extract, project, evaluate, aggregate — is the library entry point `siv_runner::run_project(&RunOptions) -> Result<GuaranteeReport, RunProjectError>`, and `siv-cli` is a thin printer around it)
- [x] L2 Certifier (`.siv` scenarios + Z3 and SQLite agreement + extractor `schema.siv` conformance, suite coverage & incremental determinism, `crates/siv-l2`; `certifier/` is split into `report`, `ruleset`, `worlds`, `tally`, `oracle`, `extractor` and `incremental`)
- [x] Basic fail-closed Verdict Aggregator (5 statuses + 4 semantic exit codes)
- [x] CLI (`init`, `doctor`, `binder --resolved`, `check`, `run --static`, `emit-rules`, `ingest`, `test`, `certify`, `--format human|json`)
- [x] `rules.siv.md` Projector (`siv emit-rules [--check]`)
- [x] Basic Guarantee Report (human & JSON)
- [x] Formal Extractor Contract & 6-Rung Toolkit (`siv doctor`, `sdk/python/{siv_extractor,siv_astgrep,siv_scip,siv_sarif}.py`, `skills/{discover-rules,create-rule,create-extractor,apply-rule}/SKILL.md`)

### `v1` — Core Hardening, Single Semantics & `siv-stdlib`
This phase adds schema validation before filtering, typed relationship endpoints, solver checks, optional fields, first-party extractors and SARIF reporting. A successful run describes the supplied model. It cannot establish whether the extractor recognized every relevant construct.

- [x] CI & Verdict Honesty (L0/L1 non-vacuity, `Inconclusive` on Z3 `unknown`, span-free exceptions, strict manifests, scope-keyed cache, protocol `done` record, real L2 certification cache)
- [x] Unified Front-end Semantics + Optional Fields (`field?: Type`, `has(x.f)`) + `implies` + SQL ↔ Z3 Cross-Check Oracle & Shared Semantics Matrix
- [x] Subprocess & WASM Isolation (`run_subprocess`, `StoreLimitsBuilder`, native Wasmtime cache, strict least-privilege `BackendInput`, external `trusted = true`) + Graph/Query Performance (`reaches` seeded CTE, Tarjan `acyclic`, `mm_rels`-driven `exists`)
- [x] Hardened Python SDK (synthetic `ast-grep`/SARIF fixtures, `options`, file-list payload) & Clean Reference Examples
- [x] `siv-stdlib` Rust Companion Extractors (`Code` SCIP for Python/TS/Go, `Data` SQL via `sqlparser`, `Infra` k8s YAML) + starter rulesets (`stdlib/rulesets/{data,infra,code}` with presets and examples, all L2-certified in CI) + `siv doctor` stdlib recommendations
- [x] Monotonic Baselines (`siv baseline freeze|prune|check --against`, stable fingerprints, `BASELINED` verdicts, stale-entry reporting)
- [x] `--format sarif` CLI output & Full Guarantee Report (`entities_evaluated`, real L2 tiers, mandatory L1 consistency on `siv run`, opaque rules, extractor and Back-end blind spots)
- [ ] Meta-Rules & Governance (relaxation checks for gates, baselines, exceptions and binder exclusions; stale exceptions; approval requirements)

### `v2` — Dynamic Verification, Semantic Diff & Third-Party Ecosystem
*Capability unlocked: runtime test probes with coverage obligations, PR meaning diffs, gate telemetry, and safe community package distribution.*

- [ ] Dynamic Probe Host (`Event IR` v1 over `SIV_EVENTS_OUT`, plane adapters, static-vs-dynamic coverage gating, `siv run --dynamic`, and Cross-Regime Disagreements)
- [ ] Semantic Diff Engine (`siv check --diff`)
- [ ] Gate Telemetry (relaxation history on top of the `v1` meta-rules)
- [ ] Public package registry (`DepSpec::Version`) with cryptographic lockfiles & reproducible OSS builds
- [ ] Sandboxed WASM/WASI Extractors (`wasm` in `siv.extractor.toml`)
- [ ] System Templates (`siv.template.toml`, `[templates]` in `siv/deps.toml`)
- [ ] Formal L2 Verifier Port (`siv certify --formal`)
- [ ] Remote Fact Store Cache
