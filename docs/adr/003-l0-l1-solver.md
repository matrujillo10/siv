# ADR-003: L0/L1 Solver Engine and Bounded Encoding Strategy

- **Status:** Accepted
- **Date:** 2026-12-15

## Context

`siv`'s L0 (intrinsic) and L1 (composed) analyzer must answer five formal questions over lowered `siv-ir` formulas—**satisfiability (with minimal conflicting core)**, **redundancy**, **dead rules/subsets**, **witness/counterexample synthesis** (for L2 differential testing and Semantic Diff), and **derived obligations**—supporting finite entities/relations, linear integer arithmetic (e.g., `timeout_ms = 5000`), finite aggregates (`count`, `sum`, `min`, `max`), and bounded graph reachability (`reaches`, `acyclic`).

The solver must stay fast (milliseconds to low seconds), deterministic, never require a JVM, and avoid heavy C++ FFI build dependencies in the Rust core (ADR-001).

## Options Considered

1. **SMT-LIB2 Protocol + `Z3` default solver (with `QF_LIA` bounded-scope encoding):** `siv` lowers `siv-ir` into standard SMT-LIB2 over stdin/stdout against a bundled or auto-cached `z3` binary (interchangeable with `cvc5`).
2. **Alloy / Kodkod (relational SAT):** Purpose-built for relational logic and transitive closure, but requires a JVM (slow cold-start) and scales poorly on realistic integer values (`5000ms`, `sum <= 3000`).
3. **Embedded pure-SAT solver in Rust (`cadical` / `varisat`):** Zero external binaries, but lacks native integer linear arithmetic, aggregates, and model/core ergonomics—requiring reimplementing large parts of an SMT solver by hand.

## Decision

1. **Solver Port:** Communicate over the standard **SMT-LIB2** text protocol (stdin/stdout), using **`Z3`** as the default solver binary (bundled with releases or auto-cached in `~/.siv/bin/`), while keeping the port interchangeable with other SMT-LIB2 solvers (e.g., `cvc5`).
2. **Encoding Strategy (Bounded Scope → `QF_LIA`):** Instantiate L0/L1 queries over a configurable finite domain bound $k$ (default small scope, e.g., $k = 4\text{–}8$ instances per entity, inspired by Alloy's small-scope hypothesis). Unrolling finite `forall`, `exists`, `count`, `sum`, `min`, `max`, and `reaches` over bound $k$ yields quantifier-free boolean + linear integer arithmetic (`QF_LIA`), where Z3 is strictly decidable, fast, and deterministic.
3. **Required Solver Capabilities:** Enable named assertions (`:named`) for **unsat cores** (pinpointing exact conflicting rules; the prelude sets `(set-option :smt.core.minimize true)` so cores are minimized by Z3 rather than merely small), incremental **`push`/`pop`** for fast redundancy/dead-rule sweeps, and **model extraction** to synthesize Fact IR graphs for L2 differential testing and Semantic Diff.

## Encoding Details

The bounded encoding uses these conventions (implemented in `crates/siv-solver/src/smt.rs`):

- **Scope.** `scope = k >= 1` entity slots `0..k`; `scope = 0` is rejected at the solver boundary (`SolverError::InvalidScope`, CLI exit `3`) because the unrolled quantifiers, counts and reachability tables would be ill-formed. Every `FAIL`/`WARN` message that depends on the bound states it (e.g. "No valid system exists within scope 4 ..."); a bounded `UNSAT` is not a proof for larger scopes, and `siv` does not raise the scope automatically.
- **Symbols.** `in_<type>_<slot>`, `bc_<boundclass>_<slot>`, `attr_<root>_<field>_<slot>`, `has_<root>_<field>_<slot>`, `rel_<relation>_<u>_<v>` are built from `sanitize(name)`, which is injective and never emits `_` (`_` -> `$u`, `$` -> `$$`, other non-alphanumeric characters except `.` -> `$x<hex>$`), so the `_` that joins components is unambiguous (`A.b_c` and `A_b.c` never alias).
- **Strings.** Each literal in the active rules or scenario has a distinct integer code. Extra codes cover all string-valued slots in the bounded model, including both sides of a temporal rule. Equal codes always decode to the same string. Distinct codes decode to distinct strings.
- **Fixed text predicates.** For each nonliteral code available to a tested field, record one Boolean per distinct operator and literal pattern. Literal codes use their actual answers. Positive prefixes must form a chain by extension. The same holds for suffixes. A positive test implies every shorter test of the same kind that it entails and every tested substring of its pattern. The empty pattern is always true for a present value. This retains quantifier-free linear integer arithmetic with Booleans.
- **Realizability.** A fresh value can use the longest true prefix, every true substring, then the longest true suffix, even when the end components are empty. Separate components with a Unicode scalar absent from all literals. A tested pattern cannot span that separator. Varying the separator run length gives distinct codes distinct values. If the literals exhaust the alphabet, encoding fails explicitly. L2 reconstructs the actual strings and checks the resulting worlds against the runtime.
- **Typed relations.** `rel_R_u_v => in_Recv_u /\ in_Param_v` for every relation `R(Recv, Param)` and every slot pair, so a link (and every intermediate hop of `reaches`, and every node tested against `avoiding`) is a member of the relation's types.
- **Aggregates.** `count`/`sum` are sums of per-slot `ite` terms; `min`/`max` are left folds whose accumulator is bound with nested `let`s, so the text is linear in `scope` (ADR-008, amendment 9).
- **Process robustness.** Each `check-sat` is bounded by `(set-option :timeout <timeout_ms>)` (answer `unknown` -> `Inconclusive`), and a host watchdog kills a solver that stops answering; stdout/stderr are size-capped (ADR-008, amendment 9).
- **Determinism.** The SMT text is a pure function of the merged model: all iteration is over ordered collections (or is sorted, for the hash-map-backed subset-parent table and for relations), so encoding the same model twice yields byte-identical text and declaration order of subsets, fields and relations does not change it. Rule order (`rule_<n>` names) follows the ruleset.

## Consequences

### Positive
- Single solver handles relations, realistic integers, aggregates, graph reachability, unsat cores, and concrete witness generation.
- Zero C++ FFI build overhead in Rust; compiles in seconds and remains solver-agnostic via SMT-LIB2.
- Quantifier-free `QF_LIA` encoding prevents Z3 `unknown` timeouts on quantified graph formulas.

### Negative / Trade-offs
- Requires shipping or auto-caching the `z3` binary alongside `siv`.
- Bounded `UNSAT` proves no valid system exists up to scope $k$ (configurable upward when deeper checking is desired).
- `siv` must implement a clean `siv-ir` → SMT-LIB2 translator and SMT model → Fact IR parser.
