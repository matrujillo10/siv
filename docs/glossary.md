# `siv` Glossary

Quick-recall index of every core term in `siv`, grouped by mental-model block.

---

## Foundation

| Term | Plain Definition | Analogy |
|---|---|---|
| **`siv-ir`** | The shared intermediate data contracts (Metamodel, Rule, Binder, Fact/Event, Verdict, Guarantee) spoken by all components. | A universal power outlet standard so every module plugs in cleanly. |
| **System** | The full set of architectural conventions, boundaries, and invariants spanning code, data, components, infra, and deployment. | The structural blueprint and building code of an entire building, not its furniture. |
| **Invariant** | A property that must hold across the system (e.g., *"no physical deletes on customer records"*). Distinct from the check that tests it. | The law itself, separate from how an inspector measures compliance. |

## 1. The Laws (Rules, Metamodels & Templates)

| Term | Plain Definition | Analogy |
|---|---|---|
| **Metamodel** | A typed, abstract vocabulary of entities, attributes, relations, and subsets for a domain (e.g., `Table`, `Column`, `Timeout`). | The definitions of chess pieces before a game begins. |
| **Subset** | A typed classification refining an entity (`subset TenantScoped of Table`). One entity may belong to multiple subsets simultaneously. | Overlapping tags with full type checking (e.g., a table being both `TenantScoped` and `DataRecord`). |
| **Rule Front-end** | The declarative, human-readable, self-contained, L0/L1-analyzable interface of a rule—including its parameters, `invariant` block, and docs. | The written statute in a legal code. |
| **Rule Back-end** | A pure, deterministic verifier (`Fact Store -> Findings`) implementing a rule, declaring its own `regime` and `blind_spots`. Can be *declarative*, *programmatic*, or *formal / model checking*. | The inspector's concrete test procedure and warranty scope. |
| **Opaque Rule** | A check whose logic cannot be expressed in the L1-analyzable fragment (e.g., similarity heuristics). Executed normally, but excluded from L1 and counted in the Guarantee Report. | An off-spec inspection explicitly stamped *"not covered by consistency check"*. |
| **System Template** (`v2`) | A packaged, pre-verified (**L0-consistent**) bundle of metamodels, rules, and binder presets describing a full cross-layer system archetype. | An executable cloud reference architecture that extends into code, data, and runtime. |

## 2. The Plug (Binders)

| Term | Plain Definition | Analogy |
|---|---|---|
| **Binder** | Project-local mapping that connects concrete project artifacts, relations, and cross-layer component identities to imported metamodel subsets, preserving L1 across packages. | The wiring harness connecting generic rules to your specific system. |
| **Intensional Binding** | Binding by global class/selector (`all tables in schema public except X`) rather than enumerating individual instances, so new code created by agents is covered automatically. | Saying *"every vehicle on this road"* instead of listing license plates by hand. |
| **Binder Preset** | A reusable, importable set of standard bindings for a specific technology stack (e.g., Python + Postgres + K8s). | A ready-made adapter plug for a common stack. |
| **Mandatory Coverage (Unclassified Policy)** | Policy that fails the run when an extractor discovers a new entity (e.g., table or HTTP client) not matched by any binding or explicit exclusion. | An airport gate that flags any untagged bag instead of waving it through. |

## 3. Consistency & Fidelity (L0, L1 & L2)

| Term | Plain Definition | Analogy |
|---|---|---|
| **L0 (Intrinsic Consistency)** | Verifying that the rules inside a single package or System Template do not contradict each other—before any project binding. | Checking that a single law book doesn't contradict itself before adopting it. |
| **L1 (Composed Consistency)** | Verifying that active rules across multiple imported packages + the project Binder do not contradict each other, contain dead/redundant rules, or hide impossible obligations—*before* inspecting project code. | A constitutional check verifying that combined laws do not cancel each other out in your jurisdiction. |
| **Model Merger** | Component that flattens modular Binders (with strict conflict detection) and merges imported metamodels into one unified model for L1. | Merging separate floor plans into one master blueprint before checking conflicts. |
| **L1 Solver** | Logic engine answering 5 formal questions on the merged rules: satisfiability, redundancy, dead rules/exceptions, witness/counterexample synthesis, and derived obligations. | An automated legal analyst testing whether any compliant building can exist. |
| **Semantic Diff** (`v2`) | Using the L1 Solver to compare rule-set versions ($R_{old}$ vs. $R_{new}$) and surface concrete examples whose verdict flips from `PASS` to `FAIL` (or vice versa). | Showing a concrete case that used to be legal and is now illegal, instead of a raw text diff. |
| **L2 (Fidelity Evidence)** | Evidence that a Back-end faithfully implements its Front-end (`.siv` `scenario` blocks + oracle-guided Z3 differential tests + optional machine-checked formal proof) and that Extractors match multi-size fixtures (`small`/`medium`/`large`). | Calibrating a scale to prove it measures what it claims to measure. |

## 4. Observation & Evaluation

| Term | Plain Definition | Analogy |
|---|---|---|
| **Extractor** | External, stack-specific module that reads declared static artifacts (code, SQL, IaC, manifests) and emits `Fact IR` (JSONL) tagged with `source_file` and `line`. Declares `per_file` or `directory` cache granularity. | A scanner turning varied blueprints into uniform index cards. |
| **Fact IR / Event IR** | The minimal JSONL wire contracts spoken between external Extractors (`entity`/`relation`) or Dynamic Probes (`event`/`coverage`) and `siv` Core's Fact Store. | Standardized index cards dropped into the intake tray. |
| **Dynamic Probe** (`v2`) | External adapter that observes controlled pre-deploy test runs via `SIV_EVENTS_OUT`, emitting `Event IR` (runtime events and coverage markers). | A stress sensor attached during a lab load test. |
| **Live Probe** (`v2`) | Post-deploy observer that *consumes* existing observability or cloud state over time windows (no custom instrumentation). | Reading live gauges from an already-installed building monitoring system. |
| **Coverage Obligation** (`v2`) | Explicit declaration of which routes, operations, or data scales a dynamic check must exercise; missing coverage reports `NO_EVIDENCE`, never `PASS`. | Requiring that a brake test actually drove the car before stamping it safe. |
| **Fact Store** | Embedded SQLite cache (`.siv/cache/facts.db`, gitignored) keyed by `(extractor_id, version, scope_key, content_hash)` storing static facts and ephemeral per-run dynamic events. | An indexed filing cabinet where only cards for modified blueprints are replaced. |
| **Back-end Runner** | Controlled host executing Back-ends with least-privilege Binder-projected fact visibility across declarative SQLite, sandboxed WASM/WASI (`wasmtime`, zero net/disk from `v0`), or controlled formal subprocesses. | A sealed testing lab where each inspector runs with gloves and no outside access. |
| **Verdict Aggregator** | Consolidates per-Back-end statuses (`PASS`, `FAIL`, `ERROR`, `NO_EVIDENCE`, `SKIPPED`) fail-closed per invariant and flags cross-regime disagreements (e.g., `static_blind_spot`). | The chief inspector combining lab and field tests—blocking sign-off if a required test never ran. |
| **`NO_EVIDENCE` vs. `SKIPPED`** | `NO_EVIDENCE` means verification was requested but evidence is missing (e.g., unexercised dynamic coverage — blocks CI); `SKIPPED` means the user intentionally excluded that regime (in `v1` only the static regime exists, so `siv run --static` skips nothing). | Missing a mandatory exam (`NO_EVIDENCE`) vs. taking only the written portion today (`SKIPPED`). |
| **Baseline / `BASELINED`** | `siv/baselines/<rule>.json` records existing violations by a line-independent fingerprint (rule instance + violating tuple); `siv run` reports them as non-blocking `BASELINED`, fails any new one, and fails stale entries until `siv baseline prune` (ADR-013). | A ratchet: the debt can shrink, never silently grow. |
| **Tolerance Regime** | How existing violations are handled for gradual adoption: strict, monotonic baseline (ratchets down only), numeric floor, or typed exceptions with reasons. | Freezing old building-code debt while blocking any new violation. |
| **TCB (Trusted Computing Base)** | Components you must trust to trust the verdict—primarily Extractors and Probes (mitigated via multi-size fixtures and live/dynamic cross-checks). | The accuracy of the measuring tape itself. |

## 5. Outputs & Governance

| Term | Plain Definition | Analogy |
|---|---|---|
| **`rules.siv.md` Projection** | Agent-facing guide generated at the repo root directly from active rules + resolved Binder names, linked to self-contained rule docs (eliminates manual doc drift). | A site handbook auto-printed from the active building code for every worker. |
| **Guarantee Report** | Transparent report showing L1 status, verdicts, verification regime, L2 strength, static-vs-dynamic disagreements, opaque rules, and declared blind spots. | An inspection certificate listing both what passed and what walls were not opened. |
| **Soundiness** | Honestly declaring the unsafe assumptions and blind spots of an approximate static check rather than claiming false perfection. | Clear warranty terms stating exactly what is and isn't covered. |
| **Meta-Rules** | Rules governing the rules themselves—requiring human approval to weaken gates/baselines/binders and flagging stale exceptions. | Internal affairs making sure nobody quietly rewrites the rulebook. |
| **Reward Hacking** | An AI agent unintentionally finding a blind spot in a *soundy* check to get a green verdict while violating the underlying invariant. | Passing an emissions test only while the test sensor is plugged in. |
