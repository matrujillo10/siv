# ADR-004: Incremental Fact Store and Extractor Protocol

- **Status:** Accepted
- **Date:** 2026-12-15

## Context

`siv` Core must deliver sub-second feedback loops on large repositories without re-parsing unchanged files, support cross-layer facts (code, SQL migrations, K8s/IaC, tests), and avoid the `jqAssistant` trap of maintaining monolithic parsers for dozens of languages inside the core engine.

## Options Considered

### Fact Store
1. **Embedded `SQLite` (`rusqlite`, bundled):** Local cache file (`.siv/cache/facts.db`) and separate manual inputs (amendment 2), ACID transactional diff invalidation, native `COUNT`/`SUM`/`MIN`/`MAX`, `WITH RECURSIVE` (`UNION`) for bounded graph reachability (`reaches`/`acyclic`), and easy SQL debugging.
2. **Embedded Rust Datalog (`ascent` / `crepe`):** Compile-time macro schemas do not support dynamic user-imported metamodels at runtime and lack built-in diff persistence.
3. **Key-Value Store (`redb`) + custom query engine:** Forces reimplementing relational joins, secondary indexes, and aggregates by hand.

### Extractor Architecture
1. **Declarative YAML/Tree-sitter query engines baked into `siv` Core:** Risks growing an ad-hoc string expression DSL inside TOML and bloats the core binary with dozens of language grammars.
2. **WASM/WASI-only from `v0`:** Portable and sandboxed, but blocks wrapping existing CLI ecosystems (`terraform`, `python ast`, `scip-*`, `kubectl`).
3. **Minimal `Fact IR` (JSONL) protocol with all extractors external to `siv` Core:** Keeps `siv` Core tiny and stack-agnostic while supporting Push (`siv ingest`) and CLI subprocess extractors in `v0`, and WASM/WASI (`wasmtime`) + SCIP adapters over the exact same protocol in `v1`/`v2`.

## Decision

1. **Fact Store (`SQLite` bundled):** Store extracted facts in a local SQLite database (`.siv/cache/facts.db`) indexed by `(extractor_id, extractor_version, scope_key, content_hash)`. SQLite also serves as the direct query engine for declarative Back-ends lowered from `siv-ir`.
2. **Explicit Cache Granularity (`per_file` | `per_target`):** Every extractor declares its cache scope:
   - `per_file` (default): incremental file-by-file invalidation via content hash (code, K8s YAML, Terraform files).
   - `per_target`: combined hash over a target directory for order-dependent artifacts (e.g., cumulative SQL migrations with `ALTER`/`DROP`, or SCIP indexes).
3. **Single `Fact IR` (JSONL) Envelope, Extractors Outside Core:** `siv` Core embeds **no** language-specific parsers or query DSLs. It defines only the minimal `Fact IR` envelope (`entity` and `relation` lines tagged with `source_file` and `line`) while extractors freely choose their domain type/attribute names (mapped later by the Binder).
   - **`v0` ingestion:** `siv ingest` (Push from tests/CI/scripts) + CLI subprocess extractors (`stdin` JSON payload — scopes to extract, their exact file lists and consumer `options`, ADR-012 amendment 5 — → `stdout` JSONL, marked `trusted`). Reference extractors ship as separate packages.
   - **`v1`/`v2` evolution:** SCIP semantic adapters and sandboxed WASM/WASI (`wasmtime`) extractors plug into the exact same `Fact IR` contract.

## Consequences

### Positive
- `siv` Core remains small, fast, and completely stack-agnostic.
- Incremental invalidation stays exact for both independent files (`per_file`) and cumulative artifacts like SQL migrations (`per_target`).
- Unifies static extractors, dynamic test probes, and external CI tools behind one tiny JSONL contract.

### Negative / Trade-offs
- External CLI extractors in `v0` rely on host runtimes and are unsandboxed (strict sandboxing arrives with WASM/WASI in `v2`).
- Requires shipping 2–3 crisp reference extractor packages alongside `v0` so onboarding works smoothly out of the box.

## Amendments (`v1`)

1. **Store robustness (`PRAGMA` contract of `.siv/cache/facts.db`):** every connection sets `busy_timeout = 5000` ms *before* anything else, so two `siv` processes (or an editor plugin) on the same project wait for each other instead of failing with `SQLITE_BUSY`. The file is stamped with `PRAGMA application_id = 0x53495646` (`"SIVF"`) and `PRAGMA user_version = <schema version>` (currently `2`). Opening checks both inside one `BEGIN IMMEDIATE` transaction, so concurrent openers serialize, and applies this policy, never silently misreading a store:
   - **same version:** used as is;
   - **older version written by `siv`** (including the unversioned `v0` layout): only automatic data may be rebuilt. Refuse an incompatible store containing manual inputs.
   - **newer version** (a newer `siv` wrote it): refused with `incompatible Fact Store ...: it was written by a newer siv; upgrade siv`. It is never downgraded in place;
   - **not a `siv` store** (another `application_id`, or an unrelated SQLite database that carries a `user_version` or tables): refused untouched, never given `siv` tables.
   Hot statements (cache lookups, scope clearing, ingest inserts, projection inserts) go through `prepare_cached`.

2. **Separate manual inputs.** Manual scopes live in `.siv/data/ingest.db` (application ID `0x53495649`, SIVI). Only automatic extraction writes to `.siv/cache/facts.db`. Ordinary project handles use `ATTACH` and connection-local union views for projection, collision checks, attribution and statistics. All writes explicitly target the owning database. The low-level single-file API remains available for isolated stores.

   Project opening moves legacy schema-v2 manual scopes before normal use or cache clearing. SQLite WAL cannot guarantee a single crash-atomic commit across two files. We first commit the durable copy with full synchronization, then remove matching legacy rows in a separate transaction. Retry recognizes the same scope and content hash, including zero-record scopes. Conflicting hashes and ambiguous legacy ownership fail closed. No manual inputs are loaded for governance.

3. **Verification evidence.** Keep one replaceable generation in the disposable database. Cache a validated projection summary and the unfiltered evidence for each conclusive declarative query. The key includes the engine and evidence versions, resolved schemas, binder and source choices, bound classes and relations, and a digest of the actual raw rows including manual scopes, file names, line numbers and multiplicity. Each query also depends on its effective parameters, normalized declaration, summary and the typed guards used in its SQL. A change in these inputs prevents reuse of that query. Bump the format version whenever validation, projection or evaluation semantics change.

   A hit may skip projection only when all required evidence is available and no backend needs live model rows. Discovery, extraction checks, consistency analysis, policy application and report construction retain their own contracts. Recompute all exemptions and baseline dispositions using current policy. Protected comparison always builds an independent projection. On absent, damaged or incompatible evidence, fall back to projection and evaluation. Discard a pending write if either store changed concurrently. The checksum detects accidental damage. Like the automatic fact store, this local cache assumes a trusted workspace.

4. **Invalidation by raw facts.** Hash entity rows by producer and type, and edges by producer and relation name. Reuse the coverage analysis to project each group's possible contributions through subset ancestors, explicit bindings and transitive relation implications. Select the resulting groups using each rule's declared and lowered inputs, including quantifiers, aggregates and graph endpoints. Track additions, removals, attributes and source locations. Use all facts for typed exceptions or ambiguous group ownership.

   The whole-model validity check remains separate. A change to any fact forces full binding and graph validation before saved results can be used, including when the changed group supplies no active rule. A failed projection blocks all rule results. No projected tables or intermediate SQL results are persisted.
