# ADR-006: Dynamic Probes (Unit / Integration Tests) and Coverage Obligations

- **Status:** Accepted (`v2` only — not implemented or exposed in `v1`)
- **Date:** 2026-12-15
- **Updated:** 2026-12-17 — Rollout moved to `v2` so `v1` focuses on a hardened static + L0/L1/L2 engine and `siv-stdlib` without unimplemented CLI/manifest stubs.

## Context

Dynamic checks verify runtime properties during controlled pre-deploy test runs (e.g., N+1 query scaling between `N=10` and `N=100`, outbound HTTP calls inside open database transactions, or transaction atomicity). `siv` Core must capture runtime events and enforce **coverage obligations** (ensuring unexercised endpoints or operations report `NO_EVIDENCE` rather than a false `PASS`) without embedding language-specific test frameworks, bytecode injection, or eBPF agents.

## Options Considered

1. **Automatic instrumentation by `siv` (eBPF / bytecode injection):** Zero test changes, but brittle across OS/CI environments and forces `siv` to build and maintain APM-grade instrumentation per language/ORM.
2. **`Event IR` (JSONL) Push Protocol via `SIV_EVENTS_OUT`:** `siv` wraps the project's existing test command (`pytest`, `go test`, `jest`, `cargo test`), injecting `SIV_EVENTS_OUT` pointing to a temporary JSONL file. Lightweight ecosystem adapters (or an in-memory OpenTelemetry exporter) emit standardized `event` and `coverage` records, which `siv` ingests into SQLite upon test completion.
3. **Wire-level local DB/HTTP proxy:** Minimal code changes, but loses operation/test/scale context needed to correlate queries to endpoints and enforce coverage obligations.

## Decision

1. **`Event IR` (JSONL) over `SIV_EVENTS_OUT`:** Dynamic probes follow the exact same Push/JSONL philosophy as static extractors (ADR-004). `siv` runs the test command configured in `siv/runtime.toml` (`[probes.dynamic]`) with `SIV_EVENTS_OUT` set, then ingests the emitted JSONL lines into ephemeral per-run event tables in the SQLite Fact Store (unlike static facts, dynamic events are **not** file-hash cached across runs).
2. **Two Record Kinds in `Event IR`:**
   - `event`: runtime observation tagged with operation/context (e.g., `sql.Query`, `http.OutboundCall`, `op`, `scale`, `tx_open`).
   - `coverage`: explicit marker stating which operation/endpoint and scale/case was exercised by a passing test.
3. **Static-vs-Dynamic Coverage Enforcement:** After ingestion, `siv` cross-checks `coverage` records against the target entities discovered by static extractors (e.g., all bound endpoints). Any required entity missing coverage is reported as **`NO_EVIDENCE`**, never `PASS`.
4. **OpenTelemetry Alignment:** Ecosystem adapters (e.g., `siv-probe-pytest`, `siv-probe-otel`) live outside `siv` Core. Supporting an OpenTelemetry-to-`Event IR` adapter prepares a seamless bridge to future post-deploy **Live Probes**.

## Consequences

### Positive
- `siv` Core stays 100% language-, ORM-, and test-runner-agnostic across macOS, Linux, and CI.
- Unifies static extractors (`Fact IR`), dynamic test probes (`Event IR`), and future live probes behind one coherent JSONL → SQLite → Back-end Runner architecture.
- Eliminates silent false greens from skipped or deleted tests via static-vs-dynamic coverage cross-checking.

### Negative / Trade-offs
- Each project requires a small one-time test hook/adapter setup (or OTel test exporter) to write `SIV_EVENTS_OUT`.

## Amendments (`v1` / `v2` Rollout)

- Dynamic Probes are deferred to **`v2`** and nothing in this ADR is implemented in `v1`. The `siv run --dynamic` flag does not exist (the argument parser rejects it), and a `[probes]` / `[probes.dynamic]` table in `siv/runtime.toml` fails to load with an explicit `unsupported in v1` error rather than being silently ignored. For manual observations, declare a producer schema and feed `siv ingest` Fact IR entities and relations. Event IR records and automatic dynamic coverage checks are deferred to `v2`.
