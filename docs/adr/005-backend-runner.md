# ADR-005: Back-end Runner and Execution Protocols

- **Status:** Accepted
- **Date:** 2026-12-15

## Context

In `siv`, a Rule separates its **Front-end** (formal `.siv` invariant or `opaque` declaration) from one or more **Back-ends** (the verifiers that evaluate extracted facts/events and emit binary verdicts). Because Back-ends operate exclusively on **Binder-projected Metamodel facts**—never reading repository files directly and independent of any project's source language—their execution contract can be strictly portable, deterministic, and isolated.

Verification `regime` (`exact_static`, `soundy_static`, `dynamic`, `live`) and `blind_spots` are declared per Back-end (in `backend.toml`), since a single Front-end may have multiple Back-ends with different strengths and cadences.

## Orthogonality: Front-end (L0/L1) vs. Back-end (Execution)

Whether a rule is analyzable by L0/L1 (`formal` vs. `opaque`) is orthogonal to how its Back-end executes, with one exception (`opaque` rules cannot use a declarative SQLite Back-end because they have no `.siv` formula):

| Front-end (L0/L1) | Valid Back-end Kinds |
|---|---|
| **Formal (in L0/L1)** | `declarative` (SQLite) · `programmatic` (WASM) · `formal` (Model Checking) |
| **`opaque` (excluded from L0/L1)** | `programmatic` (WASM) · `formal` (Model Checking, e.g., distributed temporal protocols) |

## Decision

The **Back-end Runner** enforces least-privilege fact projection (passing only Binder-mapped facts for the rule's declared metamodel), fault isolation, and deterministic timeouts across **three Back-end kinds**:

1. **Declarative (`declarative` — default for `.siv` rules):**
   - Executed natively in Rust by lowering the rule's `siv-ir` invariant directly to SQL over the SQLite Fact Store (ADR-004).
   - Zero external code, millisecond execution, and **L2-exact by construction** (the Front-end *is* the Back-end).
2. **Programmatic (`programmatic` — `WASM / WASI` via `wasmtime` from `v0`):**
   - Used for `opaque` checks, dynamic/statistical evaluators (e.g., N+1 query scaling across test sizes), or soundy static heuristics over projected facts.
   - Authors compile pure fact-in / finding-out logic (typically written in Rust, Go, or other WASM-friendly languages) into a single portable `.wasm` module.
   - `siv` runs it inside `wasmtime` with **zero network access, zero filesystem access, and strict wall-clock and memory budgets from `v0`** (Amendment 2), passing projected facts + params over stdin JSON and reading findings as JSONL from stdout.
3. **Formal / Model Checking (`formal` — controlled subprocess):**
   - Wraps native verification tools (Lean, Quint, Apalache, Z3) evaluating extracted state machines or structural models from the project.
   - Uses the same JSON/JSONL contract over stdin/stdout with enforced time/memory limits, returning `PASS` or findings with an exact counterexample `trace`.

## Back-end stdout protocol (`v1`)

Programmatic (WASM) and formal Back-ends read one `BackendInput` JSON document on stdin and write **JSONL** (one JSON object per line) on stdout. Both runners share a single parser, so the rules below are identical for the two kinds. Blank (whitespace-only) lines are ignored everywhere; stderr is diagnostic only and never parsed.

```text
stdout   := (finding)* done              -- `done` is the LAST non-empty line, exactly once
finding  := {"kind":"finding"?, "entity_id": str, "message": str,
             "source_file": str = "", "line": uint = 0, "trace": [str] = []}
done     := {"kind":"done", "status":"pass" | "status":"fail"}   -- no other fields
```

- **Findings** may be *tagged* (`"kind":"finding"`) or *untagged* (no `kind` key). Untagged findings are accepted so pre-amendment Back-ends keep their record shape; the safety property comes from the mandatory `done` record, not from tagging. The golden-set Back-ends and every in-repo example emit tagged findings; new Back-ends SHOULD do the same.
- **`done`** carries exactly `kind` and `status`; extra fields, a missing `status`, or any `status` other than the lowercase strings `"pass"` / `"fail"` are rejected.

Every violation of the grammar yields `ERROR` with `ErrorKind::InvalidOutput` (`invalid_output`), an empty findings list, and a message stating what was expected and what was seen (quoted lines are bounded to 160 characters). The Back-end never produces `PASS` or `FAIL` from malformed output (**fail closed**):

| Observed stdout (process exited `0`) | Verdict |
|---|---|
| empty / whitespace only; or findings but no `done` (incl. truncated output) | `ERROR invalid_output` ("missing closing record") |
| a non-empty line after `done` (incl. a second `done`, any status) | `ERROR invalid_output` |
| `kind` other than `"finding"` / `"done"`, or a non-string `kind` | `ERROR invalid_output` |
| a line that is not a JSON object, or a finding lacking `entity_id` / `message` | `ERROR invalid_output` |
| `done` with unknown `status`, missing `status`, or extra fields | `ERROR invalid_output` |
| `done.status = "pass"` **and** ≥ 1 finding (contradictory) | `ERROR invalid_output` |
| `done.status = "fail"` **and** 0 findings (contradictory) | `ERROR invalid_output` |
| `done.status = "pass"`, 0 findings | `PASS` |
| `done.status = "fail"`, ≥ 1 finding | `FAIL` (each finding is reported; `trace` is appended to the message) |

Process-level failures keep their pre-existing classification and are evaluated *before* stdout is parsed: a non-zero exit code or a WASM trap is `ERROR crash` (a `done` record on stdout does not rescue it; a trap reads `trap: ...`, a refused memory request `memory limit exceeded ...`), and exceeding `timeout_ms` is `ERROR timeout` (see Amendment 2). Stdout bytes that are not valid UTF-8 are decoded lossily, so they surface as an `invalid_output` JSON error rather than being mistaken for empty output.

Minimal conforming output of a Back-end that found one violation:

```jsonl
{"kind":"finding","entity_id":"gw:edge","message":"timeout chain violated","source_file":"k8s/gateway.yaml","line":12}
{"kind":"done","status":"fail"}
```

The host stamps every finding with its violation fingerprint after exceptions and reconciliation, and de-duplicates the findings of one rule by fingerprint (the first one reported wins), so two Back-ends reporting the same violation yield one finding ([ADR-013](013-monotonic-baselines.md)).

Back-end authors in Rust should print the `done` line as the last statement of `main` (see `examples/golden-set/packages/timeout-chain/backends/wasm-timeout-checker/src/main.rs`); a panic or early `exit` before that line is then reported as `crash` or `invalid_output` instead of a silent `PASS`. Note that WASI preview1 `fd_write` may write a single iovec per call, so hand-written WAT modules should issue one `fd_write` per record.

## Consequences

### Positive
- Most structural and cross-layer `.siv` rules require **zero custom Back-end code** (declarative SQLite evaluation).
- Programmatic Back-ends achieve full cross-OS portability, determinism, and zero-trust sandboxing from `v0` without a throwaway unsandboxed CLI phase.
- Formal/model-checking Back-ends plug cleanly into the exact same Runner and Guarantee Report pipeline, supporting both L0/L1-analyzable rules and `opaque` temporal/concurrency properties.

### Negative / Trade-offs
- Writing programmatic Back-ends in heavy scripting runtimes (e.g., Python → WASM) produces larger artifacts; programmatic check authors are steered toward Rust/Go/WASM-native ecosystems.
- Requires shipping/installing external native verification binaries when a project adopts a `formal` model-checking Back-end.

## Amendments (`v1`)

1. **Mandatory Closing Protocol Record:** Every programmatic (WASM) and formal Back-end MUST emit a final JSONL record `{"kind":"done","status":"pass|fail"}` on stdout. Exiting `0` with empty or truncated stdout (missing `done`) is classified as `ERROR` (`invalid_output`), never `PASS`. The exact grammar and its fail-closed rules are specified in [Back-end stdout protocol (`v1`)](#back-end-stdout-protocol-v1).
2. **Enforced WASM Budgets, Deterministic WASI & Safe Caching:** the programmatic runner (`crates/siv-runner/src/wasm.rs`) gives every Back-end run a fresh `wasmtime` engine, store and instance with the following guarantees. Each outcome below is an `ERROR` verdict with an empty findings list; none can panic or abort the host (a panic inside the runtime is caught and reported as `crash`).
   - **Resource budget.** A `StoreLimitsBuilder` limiter caps linear memory (`memory_limit_mb` in `backend.toml`; optional, default **256 MiB**, valid range 1..=4096, anything else is `ERROR crash` naming the field), table elements (100 000), instances (1), tables (16) and memories (4). A request to grow linear memory past the budget (including a module that *declares* more than the budget up front) is reported as `ERROR crash` with a message starting `memory limit exceeded` that names the budget and the manifest field. The violation is remembered by the limiter, so it is an `ERROR` however the guest reacts to the refusal (trap, `unreachable` after a failed allocation, or even carrying on and printing `pass`): a Back-end that was starved of memory may have degraded its answer, so no `PASS`/`FAIL` is trusted.
   - **Timeouts and traps are told apart by their `Trap`.** The wall-clock budget `timeout_ms` is enforced with epoch interruption (a ticker thread increments the epoch every 25 ms; the deadline is `ceil(timeout_ms / 25)` ticks, `timeout_ms` is clamped to at least 50). Only a `wasmtime::Trap::Interrupt` is `ERROR timeout` (`timeout: the WASM Back-end did not finish within N ms ...`). Every other trap (`unreachable`, out-of-bounds access, division by zero, stack exhaustion, ...) is `ERROR crash` with a message `trap: <wasmtime trap text>` (+ stderr excerpt). Elapsed time is never used to classify a failure.
   - **Deterministic WASI** *(deliberate behavior change from `v0` for any WASM Back-end relying on clocks, randomness or sleeping)*. The guest's whole world is stdin (the `BackendInput` JSON), stdout and stderr: no preopened directories, no environment variables, no arguments, no sockets (TCP/UDP/DNS denied), and
     - the **wall clock** (`clock_time_get(realtime)`) is frozen at the Unix epoch (0 s) and the **monotonic clock** is frozen at 0 ns (resolution 1 ns);
     - `random_get` (secure and insecure) and the insecure-seed are a fixed stream (bytes `0, 1, 2, ..., 255, 0, ...`), so no host entropy is observable (a Rust guest's `HashMap` iteration order is therefore the same on every run);
     - `poll_oneoff` (what `sleep` compiles to) returns `ENOSYS`: a host call cannot be preempted by epoch interruption, so honouring a one-hour sleep would hang the run past `timeout_ms`, and there is no time to wait for anyway;
     - floating-point NaN payloads are canonicalised in generated code.
     Consequently two runs on the same `BackendInput` produce the same stdout and verdict (except for `timeout`, which depends on host speed by nature).
   - **Compiled-module cache.** Compiling is the dominant cost of a short Back-end run, so the runner caches `Module::serialize` output, keyed by `SHA-256(module bytes || cache-key version || engine compile-compatibility hash)` (`<key>.cwasm`). Every entry starts with `SIV-CWASM-v1 sha256=<hex of payload>` and the payload digest is verified **before** the bytes are handed to `Module::deserialize` (which itself rejects another wasmtime version or engine configuration). A missing, truncated, bit-flipped, foreign or version-mismatched entry is ignored, the module is recompiled and the entry rewritten (write to a temp name + rename, so concurrent runs never observe a partial file); cache I/O errors never fail a run. The cache directory is **not** `.siv/cache` of the project: a cached module is native code loaded with `unsafe` `Module::deserialize`, and a repository (or a pull request) must never be able to ship one, so the default is the per-user cache (`$XDG_CACHE_HOME/siv/wasm`, `~/.cache/siv/wasm`, `%LOCALAPPDATA%\siv\wasm`). `SIV_WASM_CACHE_DIR` overrides it (empty = no cache); pointing it at `<project>/.siv/cache/wasm` is a conscious trust decision for a project you control. The cache is content-addressed: deleting the directory at any time is always safe.
3. **Strict Least-Privilege Projection:** a Back-end receives the facts **its rule needs**, computed from the rule, not from its metamodel (`crates/siv-runner/src/backend_input.rs`, `build_least_privilege_input(conn, subject, env, params)`). The `siv run` path and the L2 certifier (Tier 1 scenarios and Tier 2 Z3 worlds) build the input through this one function with the same `RuleSubject`, so a Back-end is certified on exactly the input shape it gets in production. The contract for a **formal rule** (the lowered formula plus its `for` variables and `when` guard are walked once):

   | Part | Contents |
   |---|---|
   | `entities` | entities that are members of (a) a type the rule quantifies over (`for`, `forall`, `exists`, `count`, `sum`/`min`/`max`), (b) the `avoiding` type of a `reaches`, or (c) the receiver or target type of a relation the rule uses (`x.r(y)`, `reaches`, `acyclic`), so every projected tuple has both endpoints. Subtype membership counts (a `Table` quantifier sees `Table` entities that are also in a subset). Sorted by `id`. |
   | `entities[].types` | only the canonical types **from that set** the entity is a member of (sorted) - never the other types it happens to belong to. |
   | `entities[].attrs` | only the fields the rule reads (`x.f`, `has(x.f)`, in terms, filters and aggregates) on a type the entity is a member of; a bare relation endpoint carries none. Other declared fields and undeclared extractor attributes are never shared. Values: `Bool`, `Int`, string, `null`. |
   | `entities[].source_file` / `line` | always present (needed to attribute findings). |
   | `relations` | tuples of the relations the rule uses, and only when **both** endpoints are projected entities; sorted by `(name, from, to)`. |
   | `params` | the rule's resolved parameters, unchanged. |
   | `rule`, `schema_version` | the dotted rule name and `1`. |

   An **`opaque` rule** has no formula to narrow by, so it receives everything its declared metamodels define: every entity of their types and subsets with their *declared* fields, and every relation whose receiver belongs to them (and no parameters). **An empty metamodel list denies everything** (an empty input); there is no "no list means all" fallback. Entities, types and attributes outside the contract are not merely filtered from the JSON: they are never read from the store into the input. Findings may therefore only refer to entity ids present in the input. Exceptions (`except ...`) are applied by the declarative Front-end and are not part of the input. For a formal rule, report the first `for` variable's entity ID as `entity_id`. The declarative evaluator reports that entity as `entity_id` and ALL top-level `for` variables of the violating tuple as `tuple` (one finding per violating tuple, [ADR-013](013-monotonic-baselines.md)). The finding record of this protocol has no `tuple` field, so a Back-end finding is fingerprinted with `[entity_id]`; the host never invents tuple members, and a Back-end finding for a rule with several `for` variables therefore identifies only its first entity. When a custom backend reports a violation on a rule with exceptions, the host compares the declarative violations with and without those exceptions. It removes a finding only if the same ID violated the original rule and has no remaining violating tuple. Other IDs, backend errors and undecided comparisons retain their findings. The input graph stays intact so an exempt entity can still be a witness for another check.
4. **Unified Subprocess Runner (`siv-process`, `run_subprocess`):** Formal Back-ends, CLI Extractors, `git` (package resolution) and tool version probes (`siv doctor`) share a single subprocess helper living in the leaf crate `siv-process` (no `siv-*` dependencies, so `siv-pkg`, `siv-store`, `siv-runner` and `siv-cli` can all use it without cycles). It guarantees:
   - **No pipe deadlocks:** `stdout` and `stderr` are drained by dedicated threads while `stdin` is written by another.
   - **Reliable wall-clock timeout:** the child leads a new process group (Unix); on timeout, on output overflow and *after the leader exits* the whole group is `SIGKILL`ed, so grandchildren never outlive the call. A descendant that escaped the group (`setsid`) and keeps a pipe open cannot block the host: draining is abandoned after a 2 s grace period. (Windows has no process-group kill in this version: only the child itself is killed.)
   - **Scrubbed environment:** `env_clear()` plus an explicit whitelist — `PATH`, `HOME`, `LANG`, `LANGUAGE`, `LC_*`, `TZ`, `TMPDIR`/`TEMP`/`TMP`, `SIV_*` (the SDK knobs `SIV_AST_GREP`, `SIV_SCIP_INDEX`, `SIV_SEMGREP`, …) and the Windows process-start variables (`SYSTEMROOT`, `SYSTEMDRIVE`, `WINDIR`, `PATHEXT`, `COMSPEC`, `USERPROFILE`). Callers add to it explicitly: extractors via `pass_env = ["NAME", ...]` in their `[extractors.<name>]` runtime entry; `git` forwards credential agents, proxy and CA variables plus `GIT_*` and disables interactive prompts. Operators can forward further names to every child with `SIV_SUBPROCESS_ENV_PASSTHROUGH=NAME1,NAME2`. Ambient secrets (`AWS_*`, `GITHUB_TOKEN`, …) therefore never reach extractors or back-ends.
   - **Program resolution:** `resolve_program(spec)` returns the file `run_subprocess` would `exec` (the scrubbed child's `PATH`, relative entries and relative program names against `cwd`, first executable match) without launching it, and fails with the spawn's own "not found" error. The extractor host hashes that file into its cache key (ADR-012 amendment 8).
   - **Address-space limit:** `RLIMIT_AS`, applied in `pre_exec` on Linux and the BSDs, default **8 GiB** (extractors: `memory_limit_mb` in the runtime entry; everywhere: `SIV_SUBPROCESS_MEMORY_LIMIT_MB`, `0` = unlimited). It is **not** applied on macOS (the kernel ignores it) or Windows, and a failing `setrlimit` silently degrades to "no limit": the limit never makes a launch fail. JVM/Node tools that reserve huge virtual ranges may need it raised or disabled; when a failure looks like out-of-memory the error message names the knob. `git` and `siv doctor` probes run unlimited.
   - **Bounded capture:** `stdout` is capped (128 MiB for extractors, 64 MiB for formal back-ends): exceeding it kills the process group and is an error, never a silently truncated parse. `stderr` is capped at 256 KiB with an explicit `[stderr truncated ...]` marker and UTF-8-safe cut; excerpts embedded in verdicts are further capped at 1 KiB.
   - **Structured result:** exit code or signal, `timed_out`, `output_limit_exceeded`, stdout bytes, stderr text, elapsed time.

   Callers map every abnormal ending to an error, never to success: a formal Back-end that times out is `ERROR` (`timeout`, "timed out after Nms (process group killed)"), one that floods stdout is `ERROR` (`invalid_output`, "output limit exceeded"), one killed by a signal or exiting non-zero is `ERROR` (`crash`, naming the signal / status), and an extractor yields `extractor '<id>' timed out` / `failed (exit …)` / `wrote more than N bytes to stdout`.
5. **Exact `i64` Arithmetic in the Declarative Back-end (integer semantics):** `Int` is unbounded in Z3 but `i64` in SQLite, whose `+`/`-`/`*` silently promote an overflowing result to REAL (so `f + 1 - 1 == f` was *false* at `i64::MAX`) and whose `SUM` aborts the statement depending on row order. The declarative Back-end therefore never emits bare SQLite arithmetic: every `+`, `-`, scalar `*` and `sum` lowers to checked functions registered on the connection (`siv_add`, `siv_sub`, `siv_mul`, and the aggregate `siv_sum`, which accumulates in `i128` and checks only the exact total). An operation outside the signed range aborts the fast statement. Amendment 8 supersedes the original immediate-error policy for rule verdicts and binder filters. A registered scalar/aggregate function was chosen over inline SQL (`CASE` bound checks or `typeof(expr) = 'real'`) because the latter duplicates every operand per nesting level (exponential growth) and cannot raise an error without tricks, whereas a function error propagates exactly like any SQL error. Consequence: the generated SQL depends on these functions, so it is only meaningful inside `siv` (`siv emit-rules` emits Markdown, not SQL, so no emitted artifact is affected). Binder `where` filters use `checked_add`/`checked_sub`/`checked_mul` and turn an unresolved overflow into a per-entity data-quality `ERROR` (ADR-010 §4). See `docs/spec/siv-language.md`, "Integer semantics".
6. **Graph Query Evaluation in the Declarative Back-end (performance, semantics unchanged):** the three graph-shaped constructs no longer scale with the size of a transitive closure or a member scan.
   - **`reaches(x, y, via: r [, avoiding: A])` is a seeded recursive CTE.** The closure table `mm_reach_N(src, dst)` is built by `WITH RECURSIVE ... UNION` (not `UNION ALL`, so cycles terminate) seeded only from the edges of the nodes that can be the source, i.e. the members of the type of `x` (every node when `x`'s type is not a sound bound, as in exception `when` guards that re-type the target variable), and joined against the `mm_rels (canonical_rel, from_id, to_id)` index. One table is built per distinct `(via, avoiding, source type)`. With `avoiding`, edges leaving an `A` member are pre-filtered into an indexed step table first; the first edge is still unrestricted (a source or target may itself be an `A` node), exactly as before.
   - **`acyclic(r)` / `reaches(x, x, via: r)` use Tarjan SCC, not a closure.** The front end lowers `acyclic(r)` to `forall x: T. not reaches(x, x, via: r)`; the declarative back-end answers `reaches(x, x)` (without `avoiding`) from `mm_cyc_N(id)`, the set of nodes of `r` that lie on a directed cycle, computed once per relation in Rust by an iterative (non-recursive) Tarjan over the relation's tuples (`crates/siv-runner/src/declarative/graph.rs`); self-loops are cycles. Linear time and memory; a 10^5-node chain cannot overflow the stack. When a rule whose top level is (a conjunction containing) `acyclic(r)` fails, each finding message carries a deterministic cycle witness: ` [cycle in 'M.Node.r': a -> b -> a]`, a shortest cycle through the lexicographically smallest cyclic member of `T` (cycles longer than 12 nodes are elided in the middle, keeping the edge count). An `acyclic` nested under other connectives keeps its verdict but gets no witness, since the witness could name a cycle that is not what made the rule fail.
   - **`exists v: T where (<bound>.r(v) and ..)` is driven from `mm_rels`.** When a (top-level conjunct of the) body is a relation atom linking the new variable to an already-bound one, in either direction, the lowering joins `mm_rels` (probed on `canonical_rel` + the bound endpoint, via `idx_mm_rels_lookup` / the new reverse index `idx_mm_rels_rev (canonical_rel, to_id, from_id)` created by the projector) to `mm_members` (type check) instead of scanning every member of `T` and probing the relation per member; the remaining conjuncts are evaluated per matching tuple. Bodies with no such conjunct (a relation atom under `or`/`not`, no bound endpoint) keep the member scan.
   - **Additional indexed quantifiers.** For a root entity type, `exists x, y where (a.r(x) and x.s(y))` can use the required edge to restrict `x` before visiting `y`. The search for such an edge crosses only consecutive existential binders. A universal with a single relation as the premise of an implication can search the typed neighbors for counterexamples. A missing edge makes the implication true. Both optimizations retain the previous member scan for subset variables. Equality between two bound, non-null member IDs is emitted directly so SQLite can look up membership by both type and ID. See `crates/siv-runner/benches/sql_plans.md` for the controls and trade-offs.
   - **Benchmarks.** `crates/siv-runner/benches/declarative_perf.rs` (`harness = false`, `std::time`) times `reaches`, `reaches ... avoiding`, `acyclic` and a relation-driven `exists` over chain / fixed-seed random / ring graphs: `cargo bench -p siv-runner --bench declarative_perf` (10 000 nodes, best of 3), `SIV_BENCH_N=2000 SIV_BENCH_REPS=1 cargo bench ...` for a quick run, and `cargo bench ... -- ring/b.acyclic` to filter by `graph/rule`. Release numbers on the development machine (4 vCPU, best of 3; "before" = the full-closure implementation at the commit preceding this amendment, n = 10 000 unless noted):

     | case | before | after |
     |---|---|---|
     | chain `reaches` | 17.99 s at n=2 000, 87.6 s at n=4 000 (quadratic; about 9 min at 10 000) | 193 ms |
     | chain `acyclic` | 17.7 s at n=2 000 | 7.7 ms |
     | ring `acyclic` | 49.7 s at n=2 000 | 16.4 ms |
     | random `acyclic` | 11.1 s at n=2 000 | 42.6 ms |
     | random `reaches` | 9.3 s at n=2 000 | 345 ms |
     | `exists` (1 000 probes, chain / random / ring) | 2.53 s / 1.84 s / 2.24 s | 3.0 ms / 4.3 ms / 3.7 ms |
7. **Trust Boundary for External `formal` Back-ends (`v1`):** `formal` Back-ends execute native subprocesses outside the WASM sandbox. When a `formal` Back-end ships in an **external** ruleset (a `git` dependency, or a `path` dependency resolving outside the project root or inside `.siv/git-cache`) and belongs to an active rule (or any rule when `siv/ruleset.siv` is absent), `siv run` refuses to execute it unless the project opts in under `siv/runtime.toml` (mirroring ADR-012 amendment 3 for external extractors):

   ```toml
   [backends."<ruleset>/<backend_id>"]
   trusted = true
   ```

   Enforced by `LoadedProject::check_backend_trust` in `run_project_detailed` before any extractor or Back-end spawns. Sandboxed WASM (`programmatic`) Back-ends, `declarative` Back-ends, and in-repo `formal` Back-ends do not require `trusted = true`.


8. **Decisive outcomes after arithmetic overflow.** A checked arithmetic error discards the first attempt's partial rows, exception matches and counts. Retry the rule once on the same projected graph with `siv_try_*` functions. A BLOB marker lies outside the typed integer domain and distinguishes overflow from absent optional attributes. `siv_try_cmp` consumes each integer operand once and propagates the marker as SQL UNKNOWN. Comparisons with absent optional fields still produce false. Avoid duplicating a nested aggregate in a CASE guard.

   A true disjunct or a false conjunct settles the result even if the other operand overflows. Binder filters follow the same logic, including adjacent links in a comparison chain. An existential witness or a universal counterexample settles the quantifier. Both SQL plans drive eligible existential conjunctions from indexed relations. A missing edge makes such a conjunction false even when another conjunct is unknown. The retry may scan all eligible candidates. The initial query retains its first-witness shortcut.

   A decision that still needs the missing arithmetic result yields `integer_overflow`. A conclusive verdict can survive an undecidable supplemental count, reported as `coverage_kind = unknown` with no count. Required exception-domain decisions still fail closed.
