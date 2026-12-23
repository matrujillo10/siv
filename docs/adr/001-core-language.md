# ADR-001: Implementation Language for `siv` Core

- **Status:** Accepted
- **Date:** 2026-12-15

## Context

`siv` Core must deliver sub-second static feedback loops for local development and AI agents, model strongly typed intermediate representations (`siv-ir`, metamodels, ASTs, logical formulas), maintain an incremental Fact Store, communicate with an L0/L1 solver, and execute programmatic Back-ends inside a deterministic WASM/WASI sandbox.

## Options Considered

1. **Rust** — Compiled systems language with algebraic data types (`enum` + exhaustive `match`), first-class `tree-sitter` and `wasmtime` (WASM/WASI) ecosystems, single-binary distribution, and predictable latency without GC pauses.
2. **Go** — Fast compile times, trivial cross-compilation, native CUE/HCL libraries, and `wazero` (pure-Go WASM), but weaker ergonomics for compiler/AST/IR modeling (no sum types) and CGo friction with `tree-sitter`.
3. **TypeScript / Python** — Fastest prototyping speed, but weaker static guarantees for compiler-style IRs, heavier CLI startup/distribution, and weaker WASM sandboxing.

## Decision

Implement **`siv` Core in Rust**, organized as modular workspace crates to keep incremental compile times fast.

To avoid heavy C++ FFI build times and keep the L0/L1 solver port decoupled, `siv` will communicate with external SMT solvers over standard **SMT-LIB2 (stdin/stdout)**, bundling or auto-caching the solver binary alongside `siv` distributions (details finalized in ADR-003).

## Consequences

### Positive
- Strongest type safety and ergonomics for `siv-ir`, formula ASTs, Model Merger, and declarative evaluators (proven by Cedar and Ruff).
- Native, zero-CGo access to `rusqlite`/embedded stores (ADR-004), `wasmtime` for sandboxed WASM/WASI Back-ends from `v0` (ADR-005) and Extractors in `v2`, and `tree-sitter` for standalone Rust reference extractors outside `siv` Core.
- Single native binary with millisecond cold-start for local/pre-commit agent loops.

### Negative / Trade-offs
- Native Go libraries like CUE are not directly embeddable in Rust (must either design a dedicated bounded DSL for Front-end/Binders in ADR-002 or invoke CUE externally).
- Higher initial learning curve for core contributors (mitigated because most ecosystem contributions will be rule packages, extractors, and templates rather than core internals).
