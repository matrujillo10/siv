---
name: create-extractor
description: >-
  Design, implement, and L2-certify an external `siv` extractor (`siv.extractor.toml`,
  `schema.siv`, deterministic `Fact IR` v1 emitter, and multi-size L2 fixtures) by
  selecting the right program analysis technique and tool for the target technology or
  repository. Reuse indexes and facts or optimize incremental extraction.
---

# Create a `siv` Extractor

This skill guides any engineer or AI coding agent through building a trustworthy,
L2-certified `siv` extractor following `ADR-004` and `ADR-012`.

An extractor is a **structural observer** (part of `siv`'s Trusted Computing Base):
it reads repository artifacts and emits deterministic `Fact IR` (JSONL) describing
what exists—**never** pass/fail rule verdicts.

---

## Step 1: Probe Toolset (`siv doctor`) & Choose the Right Analysis Rung

First run `siv doctor --format json` to inspect the target repo's stacks and which
canonical tools are installed.

**Check `stdlib_recommendations` before writing anything.** `siv doctor` lists the first-party
`siv-stdlib` extractors that already cover SQL (`siv-extract-sql`), Kubernetes manifests
(`siv-extract-k8s`) and Python/TypeScript/Go code through SCIP indexes (`siv-extract-scip`),
whether the companion binaries are installed beside this `siv` executable,
the install command and `deps_toml` / `runtime_toml` snippets. Check the
reported executable path when several builds are installed. If one covers the surface, use it (and its starter ruleset
`siv-stdlib-data`, `siv-stdlib-infra` or `siv-stdlib-code`) instead of authoring a new extractor;
write one only for what they declare as blind spots or for a repo-specific format.

**Share work across rules.** Map requested properties to existing facts and
bindings first. Extend one extractor when checks share a parser, index and
invalidation scope. Split when inputs or refresh costs differ. Extract
the observations needed to distinguish safe and unsafe cases.

Do **not** default to regexes, and do **not** hand-roll a type checker, CFG engine, or
taint analyzer. Pick the simplest rung that soundly captures the required facts:

| Rung | Context / Property to Extract | Canonical Toolset | SDK Adapter (`sdk/python/`) | `cache_scope` | What It Captures / Limits |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **1. Format Parser** | Declarative & structured formats (SQL migrations, K8s YAML, Terraform/HCL, OpenAPI, Protobuf, TOML/JSON) | Native parsers (`sqlglot`/`sqlparser-rs`, `PyYAML`, `tomllib`, `hcl2`) | `siv_extractor.py` | `per_target` (cumulative SQL) or `per_file` (YAML/TF) | Check dialect and version support. |
| **2. Local AST / CST** | Single-file code structure & framework patterns (modules, classes, decorators, imports, timeouts, loop-local queries) | **`ast-grep`** (20+ languages via Tree-sitter) or native AST (Python `ast`, `go/ast`, `syn`) | `siv_astgrep.py` + `siv_extractor.py` | `per_file` | Supports incremental parsing by file. **Blind spot:** no cross-file types or dynamic dispatch. |
| **3. Native AST + SCIP** | Cross-file call graphs, types, inheritance & interface/`Protocol` implementations (`reaches` / `avoiding` across modules) | Native AST + **SCIP** (`scip-python`, `scip-typescript`, `scip-go`, `rust-analyzer scip`, `scip-java`) | `siv_scip.py` + `siv_extractor.py` | `per_target` | Compiler-grade cross-file symbols without hand-rolling a type checker; native AST handles local scopes (`for`, `with`, callbacks). **Blind spot:** no branch-dominance ordering. |
| **4. CFG (Dominance)** | Mandatory ordering across all branches (`if/else`, early `return`, `try/finally`) | **Semgrep OSS** (or CodeQL) | `siv_sarif.py` + `siv_extractor.py` | `per_file` or `per_target` | Captures control-flow dominance. |
| **5. Dataflow / Taint** | Value propagation `Source -> Sink` without `Sanitizer` (PII in logs, unsanitized SQL/command inputs) | **Semgrep OSS** (taint mode) or **CodeQL** (whole-program Datalog) | `siv_sarif.py` + `siv_extractor.py` | `per_file` (Semgrep) or `per_target` (CodeQL) | Models variable/taint flow. **License note:** CodeQL CLI requires GHAS for private commercial repos; `siv` Core remains strictly independent. |
| **6. Dynamic Probe** | Runtime-dependent behavior (live Postgres RLS, reflection, dynamic DI, live ORM query counts) | Manual test-runner or DB catalog hook emitting Fact IR entities and relations under a declared producer schema (`siv ingest`) | `siv_extractor.py` | N/A (manual) | Only observes exercised paths and environments. Event IR and automatic dynamic coverage are deferred. |

**Install-First, Degrade-Only-On-Refusal policy:**
- If the canonical tool for the required rung is missing (`installed: false` in `siv doctor`), **ask the user for approval to install it** using the exact `install_hint` reported by `siv doctor`.
- **Only if the user declines installation** may you degrade one rung (when still meaningful) and explicitly list the resulting gaps in `blind_spots` inside `siv.extractor.toml`.

**Hard rules on tool choice:**
- **Never use regex** to parse general-purpose programming languages, nested SQL, YAML, JSON, or HCL.
- **Keep granularity architectural:** extract coarse-grained symbols (`Module`, `Class`, `Callable`, `TxBlock`, `Table`, `Column`, `Service`, `Route`, `DataFlow`), intensional metadata (`dir`, `schema`, `namespace`, `owner_type`), and graph relations (`imports`, `calls`, `has_column`, `flows_to`). Do **not** dump low-level micro-AST statements into the Fact Store.
- If a static limitation cannot be solved cleanly at your chosen level, **document it explicitly in `blind_spots`** rather than adding fragile heuristics.

---

## Step 2: Choose Where the Extractor Lives (Distribution Mode)

All three locations use the **exact same self-contained package format**:

1. **Standalone package** (`<repo>/siv.extractor.toml`, imported via `siv/deps.toml` `[extractors]`):
   Use for reusable technology extractors serving many rules (`postgres`, `k8s`, `terraform`, `scip`).
2. **Bundled inside a ruleset** (`<ruleset>/extractors/<stack>/siv.extractor.toml`):
   Use when authoring a rule for your stack so consumers get immediate out-of-the-box value (and can opt-in via `[extractors."<ruleset>/<stack>"]` in `siv/runtime.toml`, or even import just this subfolder standalone via `subdir`).
3. **Project-local** (`siv/extractors/<name>/siv.extractor.toml`):
   Use for repo-specific conventions unique to one codebase (activated via `[extractors.<name>]` in `siv/runtime.toml`).

---

## Step 3: Design `schema.siv` First (Schema-First)

Expose raw names as `String` when the choice of names belongs to policy.
A binder filter such as `where ends_with(name, "Middleware")` can then
select a subset without encoding that convention in the extractor. Test a
matching name, a near miss and any permitted absence.

Every producer requires a schema. A missing required field fails the run even when a binder filter would omit the entity. Use a canonical `Metamodel.Receiver.relation` name to avoid ambiguity. For manual JSONL, declare `siv/ingest/<id>.siv` before calling `siv ingest --extractor <id>`.

Before writing extraction code, define the extractor's output contract in `schema.siv` using standard `.siv` `metamodel` syntax:

```siv
metamodel py {
  entity Module { path: String }
  entity Function { name: String }
  relation Module.defines(Function)
}
```

**Design checklist for `schema.siv`:**
- **Pure technology vocabulary** (avoid hardcoding rule concepts like `TenantScoped` or `PiiStorage` unless this is explicitly a repo-local specialized adapter).
- **Intensional attributes:** include `dir`/`path`/`module`/`schema`/`namespace` and native tags/decorators so Binders can classify sets of artifacts globally (`where schema == "public"`) instead of hand-listing names.
- **No verdicts:** never emit fields like `is_compliant` or `has_violation`.
- **Share entities** — Emit each function once. Link calls and transaction blocks to it so multiple rules reuse it. Preserve separate sites and same-named functions in different modules.
- **Stable canonical IDs:** pick deterministic, human-readable IDs (`postgres:public.invoices`, `py:billing.api.create_invoice`, `k8s:default/Service/api-gw`) independent of filesystem walk order.

---

## Step 4: Scaffold the Package Layout

Illustrative layout

```text
<extractor-dir>/
├── siv.extractor.toml
├── schema.siv
├── README.md
├── src/
│   └── extract.py          # (or TS / Rust / Go binary)
└── l2/
    └── fixtures/
        ├── small/
        │   ├── input/
        │   └── expected.facts.jsonl
        ├── medium/
        │   ├── input/
        │   └── expected.facts.jsonl
        └── large/
            ├── input/
            └── expected.facts.jsonl
```

Write `siv.extractor.toml` (note `[package]` and `[extractor]` sections):

```toml
[package]
name = "module-functions"
version = "0.1.0"
description = "Module-level Python functions"
license = "Apache-2.0"

[extractor]
dependencies = []
schema = "schema.siv"
cache_scope = "per_file"             # or "per_target" for cumulative/cross-file extractors
file_patterns = ["**/*.py"]          # globs scoping both discovery and cache hashing
command = ["python3", "src/extract.py"]
blind_spots = [
    "Only direct module-level definitions are included. Methods and nested functions are omitted.",
]
```

On governance builds, declare external helpers and manifests or lockfiles
in `dependencies`, relative to the package root and inside the repository.
Use `[]` only when there are none. Review native code and setup scripts
before trusting their evidence.
For governed projects, check both revisions' manifests, replay the original
L2 fixtures and use `siv govern evaluate --against origin/main` to report
impact on every consuming rule. Keep approval credentials out of extraction.
Use this manifest with the source build. Omit `dependencies` on the packaged v0.1.1 release. Keep the SDK and scope spelling aligned with the host.

### Reuse work safely

- For independent inputs use `per_file`. Let SIV send changed scopes. A Git
  diff alone misses changes to options, helpers and dependencies.
- For cross-file resolution use `per_target`. Each target is independent.
  If one fact needs code and metadata together, use one common target and
  list both patterns in `file_patterns`. Changes to another target cannot
  invalidate it. For independent facts, join them in rules instead.
  When porting a `directory` manifest, update the payload parser and
  vendored SDK to accept `per_target`. Raise `package.version` when
  changes outside the fingerprint affect output.
- Reuse a fresh index across
  checks. Track it as an input and refresh it when sources, build settings
  or dependencies change. If freshness is unknown, rebuild or report a gap.
- If updating an index by diff, remove deleted or renamed entries and
  recompute affected dependents. Emit the complete requested scope even
  when only one file changed.

---

### If the rule needs two revisions

For a temporal producer set `temporal = true` and `cache_scope = "per_target"`.
Read the candidate and previous inputs supplied by the host. Match entities
using a documented domain key and emit explicit one-to-one pairs with their
`modified` flag. Use the same declared schema on both sides. Test an addition,
a deletion, a modification and an unchanged item. Include a rename to show
whether it preserves identity. Matching IDs alone do not establish a pair.
Use `targets[0].files` for the candidate and `targets[0].previous.files`
for the base. Emit one JSON line per fact with `snapshot` and `fact`.
Matched current entities also carry `pair.previous_id` and `pair.modified`.
Omit the ordinary header. The Python mini-SDK below writes ordinary facts.
Follow [the paired protocol](../../docs/reference/extractor-contract.md#temporal-inputs)
and the Python, Go and complexity drivers in `examples/field` for paired output.

## Step 5: Implement the Extractor Using the Wire Protocol (or Mini-SDK)

### Single-snapshot protocol (`stdin` → `stdout`)
- **Illustrative `stdin` JSON payload v1** sent by `siv` (ADR-012 amendment 5):
  ```json
  {
    "project_root": "/abs/path/to/repo",
    "cache_scope": "per_file",
    "options": { "io_calls": ["mycorp.http.*"] },
    "targets": [
      {
        "scope_key": "src/api.py",
        "path": "/abs/path/to/repo/src/api.py",
        "files": ["/abs/path/to/repo/src/api.py"]
      }
    ]
  }
  ```
  - **`files`** lists, sorted and absolute, exactly the files `siv` hashed for that scope's cache key (`per_file`: the one file; `per_target`: every file under `path` matching `file_patterns`). **Read only `files`**: never walk `path` yourself, or the facts can depend on files the cache does not track (stale results).
  - **`options`** is always present (`{}` when unset). It is the project's `[extractors.<name>.options]` table from `siv/runtime.toml`, passed through as JSON, and it is part of the cache key: changing an option re-extracts. Validate it strictly (unknown keys and wrong types are errors, not silently ignored).
- **Failure contract:** if any input cannot be understood, write nothing to `stdout`, print `error: <rel_file>:<line>: <message>` to `stderr` and exit non-zero. Never emit partial facts: a missing fact is a silent false negative.
- **`stdout` `Fact IR` v1 JSONL**:
  1. First line: `{"kind":"header","schema_version":1}`
  2. Entity lines: `{"kind":"entity","id":"...","type":"<Metamodel>.<Entity>","attrs":{...},"source_file":"rel/path","line":1}`
  3. Relation lines: `{"kind":"relation","name":"<Metamodel>.<Receiver>.<rel>","from":"<id>","to":"<id>","source_file":"rel/path","line":1}`
- **Determinism requirements:**
  - Always normalize `source_file` relative to `project_root` using `/` separators.
  - Sort all emitted entities and relations deterministically (never depend on `os.walk` or hash-map iteration order).
  - Never print debug logs to `stdout` (write diagnostics to `stderr` only).

### Single-snapshot Python mini-SDK (`sdk/python/siv_extractor.py`)
For the schema and manifest above, copy `sdk/python/siv_extractor.py` next to `src/extract.py`. Save this runnable example as `src/extract.py`. It parses each file independently and emits both endpoints before connecting them.
The SDK checks the shape of the options object. The extractor must reject
unknown keys and invalid values. This example accepts no options.

```python
import ast
import sys
import tokenize

from siv_extractor import ExtractionError, ExtractorContext, run_extractor


def extract_target(ctx: ExtractorContext, abs_path: str, rel_path: str) -> None:
    if ctx.options:
        raise ExtractionError("This extractor takes no options", file=rel_path, line=1)
    try:
        with tokenize.open(abs_path) as stream:
            tree = ast.parse(stream.read(), filename=rel_path)
    except (SyntaxError, UnicodeError) as exc:
        raise ExtractionError(str(exc), file=rel_path, line=getattr(exc, "lineno", 1)) from exc
    module = f"py:module:{rel_path}"
    ctx.entity(id=module, type="py.Module", attrs={"path": rel_path},
               source_file=rel_path, line=1)
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            fn = f"py:function:{rel_path}:{node.name}:{node.lineno}"
            ctx.entity(id=fn, type="py.Function", attrs={"name": node.name},
                       source_file=rel_path, line=node.lineno)
            ctx.relation(name="py.Module.defines", from_id=module, to_id=fn,
                         source_file=rel_path, line=node.lineno)


if __name__ == "__main__":
    sys.exit(run_extractor(extract_target))
```

Choose a Python interpreter that can parse the project's syntax. Check
the exact interpreter used in the manifest against the project's Python
requirement. A `python3` probe in `siv doctor` can detect a versioned
executable that differs from your shell's `python3 --version`. Pin the
interpreter in `command` when needed, and exercise a fixture that uses
the newest syntax you rely on. Report parse failures as extraction errors.

The line component distinguishes repeated definitions. Moving a definition changes this example's ID. For projects with long-lived baselines, choose a stable domain-specific identity where possible.

`run_extractor` validates the payload strictly (`PayloadError`), checks the wire format before the host checks the producer schema, sorts the output deterministically and implements the failure contract above. For whole-program analyses (call graphs across files) use `read_payload()` / `Payload.files()` and `ExtractorContext.from_payload()` directly, analyse after reading every file, then `ctx.flush()`. See `sdk/python/README.md`.

**Prefer established parsers.** Use the language's own parser or a well-known library (Python `ast`, sqlglot, PyYAML, tree-sitter via ast-grep, SCIP indexers) instead of regexes or hand-written parsers. Pin third-party Python dependencies in a `requirements.txt` next to `siv.extractor.toml`, document the `pip install -r` step in the README, and exit non-zero with that command when the import fails. The SDK files themselves stay zero-dependency so they can be vendored.

### Native AST + SCIP Reader (`sdk/python/siv_scip.py`)
Do **not** hand-roll a cross-file type checker for call-graph extractors. Reuse (or vendor) `sdk/python/siv_scip.py` (zero-dependency binary SCIP Protobuf reader compatible with `scip-python`, `scip-typescript`, `scip-go`, `rust-analyzer scip`, and `scip-java`):

Use `per_target` and include the index and source files in the same target's
`file_patterns`. Regenerate the index when its sources change. Call this helper
once per target from `read_payload().targets`. Searching the project or
consulting an environment override can select an index outside the cache key.

```python
from siv_scip import ScipIndex

def load_index(target):
    indexes = [path for path in target.files if path.endswith(".scip")]
    if len(indexes) != 1:
        raise ValueError(f"{target.scope_key}: expected one .scip file, got {len(indexes)}")
    return ScipIndex.load(indexes[0], column_unit=None)
```

Use `index.symbol_in_span(rel_path, line, start_col, end_col)` to look up a symbol
and `index.implementations_of(symbol)` to find implementations. This helper
keeps raw columns so the SDK never opens unlisted files for conversion.
Check `index.position_encodings` before querying. Python AST columns count UTF-8
bytes. If conversion is needed, use only embedded text or sources supplied in
that target and fail if you cannot establish matching coordinates.

### Polyglot AST-Grep & SARIF/Semgrep Adapters (`sdk/python/siv_astgrep.py`, `sdk/python/siv_sarif.py`)
- **Rung 2 (`siv_astgrep.py`):** wraps `ast-grep --json` (`run_pattern`, `run_rule_file`, `parse_astgrep_json`) returning sorted `AstGrepMatch(file, line, col, text, metavars)` across 20+ languages.
- **Rungs 4–5 (`siv_sarif.py`):** parses **SARIF 2.1.0** (Semgrep `--sarif`, CodeQL `database analyze --format=sarif-latest`) and **`semgrep --json`** (`run_semgrep`, `parse_sarif`, `parse_semgrep_json`) including `code_flow` taint traces (`source -> intermediate -> sink`).

---

## Step 6: Build Representative L2 Fixtures & Certify (`siv certify`)

Exercise all emitted entity types and relations across the suite. Include
at least one matching input file. A case for ignored files can select zero.
Use unique IDs within a fixture. Compare locations and attributes as well as
IDs when investigating the first difference. Reference-only types belong
to the producer that emits them.

Name each fixture under `l2/fixtures/` for the case it exercises. Confirm
every expected case appears in the certification output. Three useful sizes
are listed below. Other fixture names work too.
- **`small/`:** minimal happy-path file (1–3 entities).
- **`medium/`:** edge cases (e.g., `ALTER`/`DROP`, nested scopes, multiple documents, comments, ignored files that do not match `file_patterns`).
- **`large/`** — Use multiple files, repeated names in different scopes and deterministic ordering. Exercise relations if the model has them.

If the extractor's behaviour depends on `options`, give a fixture an `options.json` (a JSON object next to `input/`); `siv certify` sends it as the payload's `options` for that fixture.

For a temporal fixture, keep both `input/previous/` and `input/current/`
and include snapshot labels and pair information in `expected.facts.jsonl`.
Use an ignored marker file to track an otherwise empty directory in Git.

From the consumer root, certify the sample local extractor (adjust the path for your package).

```bash
siv test siv/extractors/sample
siv certify siv/extractors/sample
```

`siv certify` automatically verifies:
1. **`[schema conformance] PASS`:** entity types, attribute names and types, relation names and the types of endpoints present in the fixture match `schema.siv`. Other scopes or producers can supply missing endpoints. Use `siv test --integration` in the consumer to check resolution after assembly.
2. **`[fixture PASS]`** for each discovered fixture against `expected.facts.jsonl`.
3. Determinism checks compare clean roots and file creation orders. Ordinary
   producers also exercise cache states, and `per_file` producers exercise
   individual edits. Paired replay compares both snapshots and their
   correspondences in fresh roots without using the cache.

---

## Step 7: Wire Into a Project (Opt-In)

1. Declare the extractor in `siv/deps.toml` (only needed for standalone extractors or `subdir` imports; omit for bundled or `siv/extractors/` local extractors).
2. Activate it in `siv/runtime.toml`. Each standalone dependency requires a runtime table under the same alias. Local and bundled extractors stay inactive until configured.
   Illustrative configuration template (replace the alias and options)

   ```toml
   [extractors."<name-or-ruleset/stack>"]
   targets = ["src"]
   # If the extractor reads a custom environment input, list only the name.
   # pass_env = ["JOB_MODE"]
   # Review external code first. Git packages, links outside the project,
   # packages in .siv/git-cache and bundles from external rulesets require consent.
   # trusted = true

   [extractors."<name-or-ruleset/stack>".options]   # optional, extractor-specific
   io_calls = ["mycorp.http.*"]
   ```
   Check `extractors[].targets[].matched_files` in the JSON report for every target, including on cache hits. Each required target must select at least one file. For a temporal extractor either snapshot can supply it. Include both `[files]` and `[previous_files]` in consumer integration cases for such an extractor. For an existing directory that may legitimately have no matching files, use `{ path = "src", optional = true }` in the array. Patterns with a slash are anchored at the project root for `per_file` and at the target for `per_target`.
   The environment is filtered. Use `pass_env` under the extractor table for additional inputs, outside `options`. Their values affect reuse. Check `profile.extractors[].cache_env` in `siv --format json run --profile` for names and presence. Test a changed input against a forced run and avoid printing sensitive values. See [environment inputs](../../docs/reference/extractor-contract.md#environment-inputs).
   Options must be representable as JSON: TOML datetimes, `nan` and `inf` are rejected when the project loads.
3. Bind both endpoint types explicitly. A relationship never adds membership. A missing, excluded or incompatible endpoint stops the run after assembly. If another producer supplies an endpoint type, declare its canonical name in the extractor manifest's `reference_types` list. When several producers emit the same name, qualify the source with the producer alias.
4. Map its technology types and relations in `siv/binder.siv` (or a reusable Preset), then run:
   ```bash
   siv check --strict
   siv run --static
   siv facts --stats   # raw counts only
   ```
   If the project tracks generated instructions, run `siv emit-rules`
   to update them. Use `siv emit-rules --check` in CI to detect drift.

Measure cold, unchanged and one-file runs, including indexing time. After
an edit, rename, deletion and helper change, compare findings and coverage
with a clean index and `siv run --no-cache`. The latter leaves the stored
facts unchanged. `siv facts --stats` shows stored counts only. Compare
producer output with the exact expected facts in fixtures for IDs,
attributes and relations.
Tell the user which work was reused, what forced a rebuild and what remains
unmeasured.
