---
name: apply-rule
description: >-
  Autonomously onboard and enforce a `siv` rule or ruleset on any target repository
  end-to-end: inspect the repo and toolset with `siv doctor`, select the exact analysis
  rung and canonical tool, reuse or build an L2-certified extractor, generate the
  project Binder, verify L1 consistency with Z3, and run static verification with
  non-vacuity checks.
---

# Apply a `siv` Rule to a Repository (Autonomous Playbook)

Use this skill whenever the user asks to apply or enforce a `siv` rule/ruleset on a
repository (e.g., *"apply `no-io-in-tx` to my repo"*, *"enforce `multi-tenant` here"*).

**Autonomy rule:** Do **not** ask the user compiler-theory questions (which AST, SCIP,
CFG, or parser to pick). Determine the exact rung, tool, extractor strategy, and binder
mappings automatically from the rule definition and the codebase. Only ask the user:
1. For approval to install a missing canonical tool (Step 2), and
2. At the end, for genuine business decisions on real violations (fix vs. `exceptions.siv`).

---

## Step 0: Probe Environment, Repo, and Target Rule

Run `siv doctor` first and inspect the requested ruleset package:

```bash
siv --project <repo-root> doctor --format json
```

Read:
- The ruleset's `siv.ruleset.toml`, `metamodel.siv`, `rules/*.siv`, and `extractors/` (if any bundled extractors exist).
- The `detected_stacks` and `tools` fields returned by `siv doctor`.
- The `stdlib_recommendations` field: for SQL, Kubernetes manifests and Python/TypeScript/Go code
  the first-party `siv-stdlib` extractors (`siv-extract-sql`, `siv-extract-k8s`,
  `siv-extract-scip`) already exist. Prefer them to a new extractor: each entry says whether the
  binary is installed, the install command, the SCIP indexer command to run in CI (code), the
  starter ruleset (`siv-stdlib-data`, `siv-stdlib-infra`, `siv-stdlib-code`) and a
  `deps_toml` / `runtime_toml` snippet. A snippet that says `trusted = true` is an external
  package that runs code on the repository: show it to the user before adding it.
- If `siv_initialized` is `false`, run `siv --project <repo-root> init`.

---

## Step 1: Classify the Required Analysis Rung Mechanically (Closed 6-Rung Ladder)

Infer the minimum sound rung directly from the `.siv` metamodel and invariant formula:

| Rung | Trigger in `.siv` Rule / Metamodel | Canonical Toolset | SDK Adapter (`sdk/python/`) |
| :--- | :--- | :--- | :--- |
| **1. Artifact Parser** | Entities represent SQL tables/columns, K8s manifests, Terraform resources, OpenAPI, TOML/YAML/JSON (no application code call graph). | Native format parser (`sqlglot`/`sqlparser`, `PyYAML`, `tomllib`, `hcl2`) | `siv_extractor.py` |
| **2. Local AST / CST** | Entities are code symbols (`Function`, `Import`, `Call`, `Client`) with local attributes/annotations and **no** cross-file `reaches(...)`. | **`ast-grep`** (20+ languages, Tree-sitter) or native language AST (Python `ast`, `go/ast`, `syn`) | `siv_astgrep.py` + `siv_extractor.py` |
| **3. AST + Semantic Graph (SCIP)** | Formula uses cross-file **`reaches(..., via: calls)`** (with or without `avoiding:`), inheritance, interface/`Protocol` dispatch, or typed receiver resolution across modules. | Native AST + **`scip-<lang>`** (`scip-python`, `scip-typescript`, `scip-go`, `rust-analyzer scip`, `scip-java`) | `siv_scip.py` + `siv_extractor.py` |
| **4. CFG (Branch Dominance)** | Invariant requires mandatory ordering across *all* control-flow paths (`if/else`, early `return`, `try/finally`, e.g. *"check auth before mutate"*). | **Semgrep OSS** (or CodeQL if interprocedural) | `siv_sarif.py` + `siv_extractor.py` |
| **5. Dataflow / Taint** | Invariant tracks value propagation from `Source` to `Sink` without `Sanitizer` (e.g. *"no PII in logs"*, *"no unsanitized input in SQL"*). | **Semgrep OSS** (taint mode) or **CodeQL** (whole-program Datalog) | `siv_sarif.py` + `siv_extractor.py` |
| **6. Dynamic Observation** | Behavior depends on live DB state (e.g. Postgres RLS), runtime reflection, or real query counts. | Test-runner / DB catalog probe emitting `Fact IR` / `Event IR` via `siv ingest` | `siv_extractor.py` |

**Important Python version check:** If `siv doctor` reports a `.python-version` (e.g. `3.14`), ensure Python extractors use an interpreter matching or exceeding that syntax version (shown in `siv doctor`'s `python3` entry).

---

## Step 2: Check Tool Availability — Install-First Policy

Check `siv doctor`'s `tools` array for `z3` (always required for `siv verify`) and the
canonical tool required by Step 1 (e.g. `scip-python` for Rung 3 Python, `ast-grep` for
Rung 2, `semgrep` for Rungs 4–5):

1. **Tool already installed (`installed: true`)** → proceed immediately with zero questions.
2. **Tool missing (`installed: false`)** → **do NOT silently degrade or hand-roll a partial replacement.** Ask the user once for approval to install the exact canonical tool, showing the exact `install_hint` from `siv doctor` and a one-sentence reason:
   > *"To verify `<rule>` accurately on `<stack>` (Rung `<N>`), I need to install `<tool>` (`<install_hint>`). Do you approve installing it?"*
3. **Only if the user explicitly declines installation:**
   - If degrading one rung is still meaningfully useful (e.g., Rung 3 → Rung 2 AST-only), proceed with explicit `blind_spots` documented in `siv.extractor.toml` and state clearly what the degraded check cannot see.
   - If degrading would render the check unsound or meaningless (e.g., Rung 5 taint without a taint engine, or missing `z3` for L1), stop cleanly and report the blocker.

---

## Step 3: Select, Adapt, or Build the Extractor

1. **Check bundled extractors first (`<ruleset>/extractors/<stack>/`):**
   - If a bundled extractor matches the repo's stack and conventions → enable it in `siv/runtime.toml` (`[extractors."<ruleset>/<stack>"]`).
   - If it matches the language/paradigm but the repo has unique idioms (e.g., custom UoW methods, custom decorators, custom transaction wrappers) → first check whether the extractor's documented `options` cover them (`[extractors.<id>.options]` in `siv/runtime.toml`); only when they do not, copy/adapt it into `siv/extractors/<name>/` (ADR-012 Mode 3) and certify with `siv test-l2`.
2. **Otherwise build a project-local extractor (`siv/extractors/<name>/`):**
   - Follow `skills/create-extractor/SKILL.md` strictly (schema-first `schema.siv`, SDK adapter for the chosen rung, deterministic Fact IR v1, `small`/`medium`/`large` fixtures, and `siv test-l2` certification until `[schema conformance] PASS` and all fixtures pass).
   - For Rung 3 (SCIP): always guard cached `.siv/index.scip` against staleness (auto-refresh via `scip-<lang>` when `.py`/`.ts`/`.go` files are newer, or fail-closed — never silently analyze a stale index).

---

## Step 4: Wire Project Configuration & Intensional Binder

Inspect the repository's real conventions (folder layout, transaction primitives, external I/O ports/clients, shared reference tables, layers) and write:
- `siv/deps.toml`: declare the ruleset (and standalone extractor if applicable).
- `siv/ruleset.siv`: enable the requested rule(s) with any required parameters.
- `siv/runtime.toml`: configure `[solver]` and opt-in `[extractors.<id>]` with exact `targets = [...]` and `trusted = true`, plus an `[extractors.<id>.options]` table when the repo's conventions need it (values must be JSON-representable: no TOML datetimes, `nan` or `inf`). Options are part of the extraction cache key.
- `siv/binder.siv`: map the extractor's `schema.siv` entities and relations **intensionally** (`where ...`) into the rule's metamodel. Do not hardcode individual file lists when an attribute predicate (`in_tx == true`, `owner_type in [...]`, `schema == "public"`) expresses the full set.

---

## Step 5: Verify, Self-Validate (Anti-False-Green), and Emit Docs

Run the full verification chain:

```bash
siv --project <repo-root> verify --strict
siv --project <repo-root> run --static
siv --project <repo-root> emit-rules
```

**Mandatory Non-Vacuity Sanity Check (never trust a silent `[PASS]`):**
If `siv run --static` returns `[PASS]` (0 findings), run `siv --project <repo-root> facts --stats`
(entity and relation counts by type and extractor) and verify that:
1. Raw entities and relations were actually extracted (non-zero entity counts, and non-zero relation counts for graph rules).
2. Every key subset or filter referenced by the rule (e.g., `tx.kind == "tx_scope"`, `AsyncBoundary`, `TenantTable`) matched a non-zero, plausible number of entities under `siv/binder.siv` (`siv binder --resolved` shows the effective bindings).
3. Optionally spot-check one real positive/safe path (e.g., `tx -> post_commit -> external_io`) to confirm the extractor and binder are genuinely seeing the codebase.

After changing an extractor's code, its `options` or the `targets`, results are re-extracted automatically (all three are part of the cache key); use `siv cache clear` (or `siv run --no-cache`) only to rule out a stale cache while debugging.

If any finding appears in `[FAIL]`, inspect the actual source file and line to confirm whether it is a **real violation** or an **extractor/binder false positive** (fix the extractor/binder before reporting).

---

## Step 6: Report Concisely to the User

Summarize in plain language:
- What was wired/built (ruleset, extractor + rung/tool used, `siv test-l2` status).
- Verification results (`siv verify --strict`, `siv run --static`, entity/edge coverage proving non-vacuity).
- Any real violations found (with clickable file:line references) — **only now** ask the user whether to fix them or record a justified exception in `siv/exceptions.siv`.
- Explicit `blind_spots` declared by the extractor: they are printed in the `Blind spots` section of the `siv run` report (and in `extractors[].blind_spots` of `siv run --format json`). Copy them from there; the report also says which rules each extractor affects.
- The `L1 consistency:` line of the report. It reads `NOT RUN` unless you ran `siv run --l1`; do not describe the rules as consistent from `siv run` alone (`siv verify --strict` is what checks that).
- For CI code-scanning annotations, `siv run --format sarif` prints SARIF 2.1.0 (same exit code; `siv run` only).
