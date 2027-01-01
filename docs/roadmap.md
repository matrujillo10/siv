# `siv` Roadmap (`v1` → `v1.x` → `v2`)

This roadmap describes the source tree. Published binaries have their own versioned guides. The [CLI migration table](reference/cli.md) lists command changes since 0.1.1.

## Working from source

- **Confidence in a verdict.** Every producer declares a schema. SIV validates facts before filtering, checks required targets and resolves typed endpoints after combining producers. Entity bindings determine membership. Relationship bindings check it. A valid model may have zero subjects for a rule.
- **Evidence.** Use `siv test` for a package or selected rule, `siv test --integration` for the consumer’s bindings and `siv certify` for the complete package. A package cannot earn credit from an unattributed failure. [Authoring guides](../skills/discover-rules/SKILL.md) include executable examples.
- **Review.** Exceptions and [baselines](reference/baselines.md) apply after evaluation. A recorded measurement and a temporal comparison answer different questions. [Try the 15 → 12 → 13 case](../examples/field/python-complexity/README.md).
- **Repeated runs.** SIV can reuse successful consistency analysis and raw findings. It checks dependencies through the affected metamodels, including fact locations. Read [the profile](reference/cli.md#profiling-an-ordinary-run) before changing the job limit. A persistent incremental projection and delta evaluation remain deferred.
- **Working examples.** [Run the six walkthroughs](../examples/field/README.md) on pinned projects or [run SIV on its own dependency graph](../siv/README.md).

---

## `v1` — Core Hardening, Single Semantics & `siv-stdlib`

### 1. CI, Verifier Honesty & Strict Configuration
**Status:** done. CI, verifier honesty and strict projection landed in PRs #1–#5; the clean `v1` surface, binder import fixes, the mandatory `done` record, blocking `NO_EVIDENCE` for opaque rules and real L2 tiers landed in the follow-up that closes this milestone.

- **CI & Test Hygiene:** GitHub Actions workflow (`cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` with `SIV_REQUIRE_Z3=1`, `.wat` WASM test fixtures requiring no `wasm32-wasip1` target, Python SDK `unittest` + vendorized SDK parity check).
- **Language Safety:** Stop subset-cycle hangs, prevent rule parameters from capturing bound variables or leaking into inlined predicates, turn silent lowering fallbacks into hard errors, and reject relation arity $\neq 1$ until n-ary relations are supported.
- **L0/L1 Solver Honesty:** Non-vacuity probes for every rule and quantified entity/subset type, `unknown` reported as `Inconclusive` (exit code `3`), span-free structural exception matching with no silent fallback plus `except <rule> for <binding_name>`, and runtime usage checks for exceptions independent of solver queries.
- **Strict Projection, Optional Fields (`field?: Type`), & Cache Integrity:**
  - Strict manifest validation (struct-based `DepSpec`, `deny_unknown_fields` on local manifests, error on extractor declared in `deps.toml` without `runtime.toml` config, `entities_evaluated` per invariant, `siv facts --stats`).
  - `field?: Type` and `has(x.f)` support across the parser, typechecker, projector, SQL and SMT. Missing required fields and type mismatches produce a data-quality `ERROR`. Raw filter comparisons on absent attributes evaluate to `false`. For declarative rules, see the [explicit presence requirements](spec/siv-language.md#typed-predicate-parameters).
  - Cache PK `(extractor_id, scope_key, id)` with payload-collision detection, version-independent pruning, extractor source/manifest hashing in cache keys, normalized `per_file` attribution, extractor timeouts, `siv cache clear`, and passing rule parameters to custom backends.
- **Clean `v1` Surface, Security & Real L2 Tiers:**
  - Remove unimplemented `v2` stubs (`--dynamic`, `--diff`, `--formal`, `DynamicProbeConfig`, `TemplateManifest`, `DepSpec::Version`, `ExtractorConfig.wasm`) from `v1` CLI/manifests.
  - Pass `--` to `git clone`/`checkout` with argument validation, key git cache by URL hash, canonicalize `subdir`, fix UTF-8 boundary slicing in `truncate_stderr`.
  - Fix diamond binder imports and resolve relative binder imports against the importing file.
  - Mandatory closing protocol record `{"kind":"done","status":"pass|fail"}` for programmatic/formal backends, blocking `NO_EVIDENCE` on active opaque rules without a backend, real L2 certification cache (`.siv/cache/l2/<sha256>.json`, defaulting to `uncertified`), and minimum-tier aggregation.

### 2. Single Semantics & SMT ↔ SQL Cross-Check
**Status:** done. Pretty-printer and goldens, `implies` and duplicate-declaration checks, SMT fidelity, one name-resolution pass with span-free `CoreLit`, the L2 SQL ↔ Z3 cross-check with non-vacuous worlds, and the shared semantics matrix landed; every divergence the matrix found (boolean operands and unsupported constructs in binder filters, enum spellings, `i64` overflow) is fixed and no longer pinned.

- **Unified Name Resolution:** Typechecker emits canonical resolutions consumed directly by `lower.rs` and `merger.rs`; canonical `CoreLit` without `Span`.
- **Pretty-Printer & Golden Tests:** `Display` for `Expr` and `CoreFormula` in `siv-ir` (replacing `<expr>` placeholders in `rules.siv.md`) and `.siv → CoreFormula` golden tests.
- **Language Completeness:** Add `implies`, statically typecheck composition/exceptions and `--can-exist` scenarios, detect duplicate declarations, and use canonical receiver names in relation keys.
- **SMT Fidelity & Cross-Check Oracle:** Equate shared-name attributes across bound classes in SMT, type relation endpoints in SMT, expand string pool domain to `[0, n_literals + scope)`, deterministic `BTreeMap` SMT output with injective `sanitize` and minimized unsat cores.
- **L2 agreement checks.** Z3 generates distinct bounded models for declarative rules. SIV replays them against SQLite. Extractor suites also exercise incremental determinism with real file mutations. A shared test matrix compares SMT, SQL and Rust binder filters.
- **Per-rule tests (C03).** Shared scenarios name the rules expected to fail. `siv test` can target a single rule without changing a certificate.
- **Package certification (C04).** `siv check` analyzes a project's logical model. `siv certify` checks the whole package and issues evidence for opaque implementations only after every check passes. An extra static implementation of a declarative rule would repeat the same calculation on the same facts. The loader rejects that pairing. The historical `differential` tier is retired.

### 3. Robustness, Isolation & Performance
**Status:** done. One `siv-process` subprocess runner (extractors, formal Back-ends, `git`, `doctor`) with process-group teardown, env whitelist and `RLIMIT_AS`; WASM memory budgets, deterministic WASI and an on-disk module cache; least-privilege `BackendInput` shared by `siv run` and L2; enforced `trusted = true`; per-query Z3 timeouts with a host watchdog, bounded buffers, `let`-bound `min`/`max` and selective `get-value`; a versioned, application-stamped Fact Store; `siv_runner::run_project`; the split certifier; seeded `reaches`, Tarjan `acyclic` and `mm_rels`-driven `exists`. Measured: golden set warm-cache `siv run` 10 ms median (release); `reaches` / `acyclic` / `exists` at 10k nodes in 193 ms / 7.7 ms / 3.0 ms on a chain.
- **Unified Subprocess Runner:** Single `run_subprocess` helper with concurrent stdin/stdout/stderr draining, process-group teardown, reliable timeouts, `env_clear` whitelist, and `RLIMIT_AS`.
- **WASM & Least-Privilege Isolation:** `wasmtime` `StoreLimitsBuilder` memory budgets, deterministic WASI (no clock/random), `Trap`-based timeout detection, native Wasmtime module cache, strict least-privilege `BackendInput`, and enforced `trusted = true` for external package extractors.
- **Z3 Hardening & Performance:** Per-query `(set-option :timeout ms)`, bounded error buffers, `let`-bound `min`/`max`, selective `(get-value ...)` in model synthesis.
- **Query & Store Performance:** Seeded `reaches` CTE + Tarjan SCC for `acyclic`, `mm_rels`-driven `exists`, `prepare_cached`, `globset` + `ignore`, SQLite `busy_timeout` + `PRAGMA user_version`, `siv_runner::run_project` library entry point, and `certifier.rs` split.
- **Targets:** Golden set warm-cache `siv run < 100 ms`; benchmarks for `reaches` and `exists` at 10k nodes.

### 4. Python SDK, Reference Extractors & Skills
**Status:** done. Extractor payload v1 (`options` from `siv/runtime.toml`, hashed into the cache key, and the exact `files` of each scope) with L2 `options.json` fixtures; a strict, fail-closed `siv_extractor.py` with per-file dispatch and fact validation; bounds-checked `siv_scip.py` with `position_encoding` conversion (about 2.5x faster load); `siv_astgrep.py` / `siv_sarif.py` tested with synthetic ast-grep, Ruff and Semgrep records; a generic stdlib-`ast` `examples/no-io-in-tx` with a consumer project and CLI tests; skills synced. (`examples/golden-set` later migrated in Milestone 5 from its temporary Python sqlglot/PyYAML extractors to `stdlib/sql` + the zero-dependency `topology-json-extractor`.) Also synthetic: the Python SDK's own SCIP tests (hand-encoded protobuf; real `scip-python`/`scip-typescript`/`scip-go` indexes are covered by `stdlib/scip`, milestone 5) and Semgrep taint traces.

- **Extractor Payload Enhancements:** `options` table from `siv/runtime.toml` passed on stdin and hashed into cache keys; matched file list passed explicitly from host.
- **Python SDK (`sdk/python/`, zero dependencies):** Unit tests for `siv_extractor.py`, hardened `siv_scip.py` (bounds checks, `.removeprefix`, `position_encoding`, fast varint), and synthetic fixtures in CI for `siv_astgrep.py` and `siv_sarif.py`.
- **Reference Examples:** Generic Python `examples/no-io-in-tx` (SQLAlchemy, Django `transaction.atomic`, context managers + `options`, generic AST walk, covered by `cli_tests.rs`) and `examples/golden-set` (now backed by `stdlib/sql` and the zero-dependency `topology-json-extractor`).
- **Agent skills** — `discover-rules` identifies candidate invariants. `create-rule` builds and tests a package, `create-extractor` supplies missing facts, and `apply-rule` binds the facts and checks coverage in the consumer.

### 5. `siv-stdlib`, Monotonic Baselines & Reporting
- **`siv-stdlib` (`v1` core surfaces as reproducible Rust companion binaries speaking `Fact IR` JSONL):**
  - **`Code` (`siv-extract-scip`):** Rust SCIP reader supporting **Python, TypeScript, and Go** (`Module`, `Function`, `Type`, `calls`, `imports`, `implements`). **Done** (`stdlib/scip`, on the `scip` crate; also `uses_type`, `overrides`, `defines_*`, `has_method` and `ExternalModule` import targets): certified by `siv certify` on real scip-python 0.6.8, scip-typescript 0.6.2 and scip-go 0.2.10 indexes; see [`stdlib/scip/README.md`](../stdlib/scip/README.md).
  - **`Data` (`siv-extract-sql`):** Rust SQL DDL/migration parser (`sqlparser`) emitting `Table`, `Column`, `Index`, `Policy`, `ForeignKey`. **Done** (`stdlib/sql`): migrations replayed to the final schema per target (Postgres, MySQL, SQLite, generic dialects); see [`stdlib/sql/README.md`](../stdlib/sql/README.md).
  - **`Infra` (`siv-extract-k8s`, `stdlib/k8s`):** Rust Kubernetes manifest parser (`saphyr`, YAML 1.2, pure Rust, per-node line numbers; not `serde_yml`, which is unmaintained and carries RUSTSEC-2025-0068) with canonical `k8s:<ns>/<kind>/<name>` IDs (`k8s:_cluster/<kind>/<name>` for cluster-scoped kinds). `cache_scope = "per_target"`, because selectors and references are resolved across the files of a target. See `stdlib/k8s/README.md`.
  - Starter rulesets over `siv-stdlib` and `siv doctor` recommending minimal stdlib extractors per detected stack. **Done:** `stdlib/rulesets/{data,infra,code}` (`siv-stdlib-data`: tenant column, RLS, policies, primary keys, indexed foreign keys; `siv-stdlib-infra`: privileged containers, non-root, pinned images, resources, readiness probes, Service selectors; `siv-stdlib-code`: layer isolation, layer calls, import cycles, forbidden external packages, ports with implementations), each with a binder preset under `stdlib/presets/` and a worked example under `stdlib/examples/`; every stdlib extractor emits qualified relation names (`sql.Table.columns`), and raw relations that bind to nothing are reported (`unbound_relations`). CI certifies all of them with `siv certify`. `siv doctor` scans the repository and prints install commands and `deps.toml`/`runtime.toml` snippets per surface. The extractor cache key now covers the executable `command[0]` resolves to.
- **Monotonic Baselines:** `siv baseline freeze [--allow-grow]`, `siv baseline prune`, and `siv baseline check --against <git-ref>` keyed by stable violation fingerprints `(rule_name, bound_tuple_ids)` independent of `file:line` and rule parameters (`params_hash` is stored in the baseline file header as audit metadata), with enforced stale-entry pruning in CI. **Done** (`crates/siv-runner/src/baseline.rs`, `siv baseline`, `siv run --allow-stale`).
- **Full Guarantee Report & `--format sarif`:** SARIF 2.1.0 output and complete Guarantee Report surfacing L1 status, `entities_evaluated`, real L2 tiers, opaque rules, and extractor blind spots. **Done** (`siv run --format sarif`, validated against the official schema, mandatory L1 consistency).

### 6. Meta-Rules & Governance

The consuming project owns the policy in `siv/governance.siv`. Use the [governance commands](reference/cli.md#verifier-governance) to review changes to rules, exceptions and baselines. CI compares both verifiers on one candidate system, then checks approvals separately.

- Track declared extractor files, directories and lockfiles in both cache keys and change detection. CI provisions the two runtimes.
- Check entity IDs and deterministic fixture replay. Compare observed coverage and violation identities by rule and backend.
- Protect policy changes, weakening, new exceptions and baseline growth. Exception dates are informational.
- Keep automatic dependency installation, multi-ecosystem inventories and enforced WASI dependency isolation for later work.

---

## Language changes after the initial v1 milestones

- **Text predicates.** [Prefix, suffix and substring tests](spec/siv-language.md#text-predicates) take a fixed pattern. The binder, evaluator and bounded solver use case-sensitive Unicode comparisons.

- **Optional reads (breaking).** The proposed advisory `has()` lint for v1.x became a type error. Authors must say whether a missing attribute excludes a subject or violates its rule. The [language reference](spec/siv-language.md#typed-predicate-parameters) describes both guard forms and the upgrade.
- **Typed predicate arguments.** A predicate can check a value shared across unrelated entity types. For example, one HTTP method policy can apply to both an outgoing request and a retry record. Optional arguments follow the same presence checks as direct reads.

---

## `v1.x` — Incremental Extensions

### Temporal extraction and rules in the source tree

A [temporal extractor](reference/extractor-contract.md#temporal-inputs) compares two file sets per target, identifies corresponding entities and reports which ones changed. A [temporal rule](spec/siv-language.md#temporal-rules) can then check a function’s complexity against its previous value even after a rename.

For a PR-level comparison, the reference side is the unique merge base of HEAD and a supplied revision. The [project default and CLI override](reference/cli.md#comparing-source-snapshots) use this same calculation. A missing revision, shallow history that omits the base or multiple merge bases must block the comparison. The candidate is either the working tree or the complete staged tree, including verifier inputs. Each materialized root retains its own tracked inventory. Staged comparisons use raw stored bytes on both sides. Local comparisons preserve working-tree bytes and apply built-in Git text and ident conversion to the reference.

Governance answers a separate question about changes to the verifier. Its explicit `siv govern --against` still selects the exact protected revision. Governance compares two verifiers against one candidate. Temporal extraction needs two source trees for one producer, including a possible uncommitted index. The two paths keep distinct revision selection and checkout requirements.

The governance evaluator can replay paired fixtures. Project-wide comparison of two temporal verifiers is still unsupported. A temporal application run does not establish approval of changes to its verifier.

### Other extensions under consideration

- **`siv-stdlib` `Api` surface:** Framework extractors (FastAPI/Flask, Express/NestJS, Gin/`net/http`).
- **`siv-stdlib` Terraform / HCL extractor:** `hcl-rs` companion binary for `Infra`.

---

## `v2` — Dynamic Verification, Semantic Diff & Ecosystem

- **Dynamic probes and cross-regime reports.** Future probes could measure runtime behavior, such as query growth under a test workload. This needs independent coverage and scenarios. A static warning and a runtime observation may legitimately differ. The event protocol, adapters and how to associate observations with rules remain future work. The current loader accepts executable backends only for opaque rules.
- **Semantic Diff Engine (`siv check --diff`):** Compare two rule-set revisions via Z3 to classify changes (stronger, weaker, equivalent, incomparable) with concrete flipping witnesses.
- **Gate Telemetry:** Track gate and baseline relaxations over time on top of the `v1` meta-rules.
- **Package Registry:** Versioned packages (`DepSpec::Version`), cryptographic lockfiles, and reproducible package builds.
- **Sandboxed WASM/WASI Extractors & Formal L2 Verifier Port (`siv certify --formal`).**
- **Remote Fact Store Cache.**
