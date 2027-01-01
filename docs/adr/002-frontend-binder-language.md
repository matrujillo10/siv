# ADR-002: Front-end, Metamodel, and Composition Language (`.siv`)

- **Status:** Accepted
- **Date:** 2026-12-15
- **Spec:** [docs/spec/siv-language.md](../spec/siv-language.md)

## Context

`siv` requires a human-readable, reviewable language for **Metamodels**, **Rule Front-ends**, and **project composition (`ruleset`, `binder`, `exceptions`)** that compiles deterministically to `siv-ir` so the L0/L1 Solver, L2 differential certifier, Semantic Diff Engine, and declarative Back-ends can all consume a single formal source of truth.

Plain YAML was already rejected for Front-ends (embedding logic in strings breaks readability, typing, and reviewability).

## Options Considered

1. **Dedicated bounded mini-DSL (`.siv`) + TOML for deps/runtime:** One small, declarative, strongly typed language parsed natively in Rust, restricted by construction to a decidable logical fragment (following Cedar's design philosophy). TOML handles pure dependency lists (`siv/deps.toml`) and local runtime/extractor settings (`siv/runtime.toml`).
2. **HCL (`hcl-rs`) + embedded expression strings:** Familiar block structure, but still requires writing a custom expression parser for invariants and loses typing/highlighting inside the most critical part of every rule.
3. **CUE + embedded mini-DSL:** Strong unification lattice for composition, but introduces two separate languages and requires bundling a Go runtime alongside the Rust core (ADR-001).

## Decision

Adopt a **dedicated, bounded mini-DSL (`.siv`)** parsed natively in Rust, paired with **TOML** strictly for `siv/deps.toml`, `siv/runtime.toml`, and package manifests (`siv.<kind>.toml`).

Key language design choices locked in:
1. **Decidable core by construction:** finite-domain quantifiers (`forall`, `exists`), boolean logic, integer linear arithmetic (coefficients are integer literals or instantiated `Int` rule parameters), bounded graph reachability (`reaches`, `acyclic`), finite aggregates (`count`, `sum`, `min`, `max`), and non-recursive named `predicate` macros. Non-decidable rules must declare `opaque rule`.
2. **Primitive types (`v0`):** `String`, `Int`, `Bool`, and `Enum` (no `Float` and no complex regex in L0/L1 formulas).
3. **Uniform rule structure:** each ordinary declarative rule declares `summary`, `docs`, optional typed parameters with defaults, and an explicit `invariant { for ... when ... assert/forbid ... }` block. A `prohibition rule` ends at its selection (amendment 9). Verification `regime` and `blind_spots` live on each **Back-end**, not the Front-end, because one Front-end may have multiple Back-ends.
4. **Explicit method-call syntax for relations:** `table.has(col)`, `gateway.fronts(worker)` (supports 2+ arguments cleanly and feels native to engineers).
5. **Typed subsets with keyword-first syntax:** `subset TenantScoped of Table` (avoids RBAC ambiguity of `role` and aligns visually with `enum`, `entity`, `relation`).
6. **Three focused composition blocks:** `ruleset` (active rules & parameter values), `binder` (intensional entity/relation mappings, presets, explicit `override`, and `unclassified` coverage policy), and `exceptions` (typed exceptions with `when` and mandatory `because`).

## Consequences

### Positive
- Single cohesive, human-readable language tailored to fast PR review and deterministic L0/L1 verification.
- Zero external runtime dependencies (parsed natively in Rust with accurate line/column diagnostics).
- Clean separation of concerns across `ruleset`, `binder`, and `exceptions` keeps binders small and auditable.

### Negative / Trade-offs
- Requires building and maintaining a small custom parser, type checker, and eventually TextMate/LSP editor support (bounded scope: ~1-page EBNF; the lexer treats keywords contextually rather than hard-reserving them: `has` and `implies` stay contextual, like `and`/`or`/`not`, recognized by the parser by position).

## Amendments (`v1`)

1. **Optional Entity Fields (`field?: Type`) & `has(x.field)`:** Entity fields are required by default; a missing required field or type mismatch during projection is a data-quality `ERROR`. Fields declared with `?` (e.g., `timeout_ms?: Int`) may be absent. Logic remains strictly **bivalued** across SMT and SQL: `has(x.f)` tests presence, and any comparison atom referencing an absent optional field evaluates to `false` in the core language. See amendment 11 for the required surface guard.
2. **Binary Relations in `v1`:** Although the grammar allows multi-argument relation signatures, `v1` enforces **arity 1** (`relation Recv.name(Arg)`) in the typechecker until full n-ary storage, projection, and backend protocol support is implemented.
3. **`implies` Operator:** Supported as a first-class boolean operator (`A implies B`; right-associative, lowest boolean precedence, both operands `Bool`) so nested `forall` bodies can express guarded implications clearly without misusing `where` (in `forall x: T where (cond implies prop)` the `where` clause is the body, not a filter). It lowers to the core `implies`; binder and exception `where` filters (matched against raw extractor attributes) do not accept it; exception `when` guards do. This operator expresses a logical condition. Its antecedent does not grant access to optional fields under amendment 11.
4. **Relative Binder Imports (`v1`, breaking change from `v0`):** Relative `import "./..."` / `"../..."` paths inside a `.siv` binder resolve relative to the **importing file's directory** rather than the project root (e.g. the root binder `siv/binder.siv` imports `"../services/*/siv.binder.siv"`; the golden set is migrated accordingly). Absolute paths are rejected, there is no silent fallback to project-root resolution, and a glob matching zero files is an `EmptyImport` error that names the importing file and, when the pattern would have matched relative to the project root, hints at the `v1` path. Preset binders may only import other presets, never local files. Each binder file (all its `binder` declarations) and each preset is flattened exactly once, so diamond imports do not collide, while true cycles fail with `ImportCycle`. See `docs/spec/siv-language.md` (Semantics rule 9).
5. **Named Exception Targets & Structural Filter Matching:** `exceptions` may target a named binding directly (`except <rule> for <binding_name>`). When targeting `for <source_type> where <filter>`, filters match structurally (ignoring source spans) with **no** silent fallback to another binding of the same type.
6. **Single Name Resolution (milestone 2):** The typechecker resolves every name once (variables by binding site, entities, subsets, relations and enum literals by canonical name) and records the result as a resolved rule; `lower_rule` only translates it and has no fallbacks (an unresolved name is an internal error), so lowering and the Model Merger (ADR-008) never re-resolve. Predicates are resolved in the caller's scope; qualified names must name a metamodel in the rule's `on` list; relations are keyed by their receiver's canonical name (most specific declaration wins, duplicates are errors); enum literals are canonical and span-free in the IR. See `docs/spec/siv-language.md` (Semantics rules 6, 14, 15).
7. **Projection of Relation Facts.** Resolve short spellings only inside the producer schema (ADR-012 amendment 9). A raw relation reaches the project by exact canonical name or through `bind relation`. Projects that previously relied on short names across namespaces must add an explicit relation binding. Follow implications transitively through chains, diamonds and cycles, once per projected relation and destination for each input edge. Reject unknown target relations. Entity bindings and direct entity types establish membership. Check both endpoints against every implied relation after all producers' facts are assembled. Missing, excluded or ill-typed endpoints abort binding before any rule evaluation.
8. **Project producer pins.** Resolve unqualified raw selectors against active producer schemas, applying the project’s exact `[binding_sources]` selections before checking ambiguity. See ADR-009 for the ownership and governance of those selections. A qualified raw selector always names its own producer.
9. **Explicit prohibitions (breaking change in `v1`).** A `prohibition rule` selects violations directly with `for` and an optional `when`. The ordinary rule idiom `forbid true` previously described in ADR-008 now fails to parse. A governed migration needs two steps. With the previous binary, change `forbid true` to the equivalent `assert false`, update dependency pins and land that version. In the next PR, use the new binary and replace the declaration with `prohibition rule`. Both verifiers must parse with the binary used for their comparison. Follow the [migration example](../spec/siv-language.md#prohibition-rules) and retest both a selected tuple and the case where the selection is empty.
10. **Quantifier scope (breaking change in `v1`).** An ungrouped `where` can hide an outer condition inside a quantifier, especially when the domain is empty. Require explicit [quantifier scope](../spec/siv-language.md#quantifier-scope) at a following binary connective. Grouping the former body preserves the AST and the existing precedence. The diagnostic gives both readings.
11. **Typed scalar predicates and optional guards (breaking change in `v1`).** Inline typed `Int`, `String` and `Bool` arguments at the call site with the same resolved bindings used by entity parameters. Require an explicit positive presence test before reading an optional field in a predicate, rule or exception guard. A `when` filter controls scope. An `assert has(x.f) and ...` obligation treats absence as a violation. Preserve raw binder filters. An aggregate skips missing values only for its own row. Optional outer operands and fields in filters need explicit guards. See the [typed predicate examples](../spec/siv-language.md#typed-predicate-parameters).

    We chose a type error over the proposed advisory lint because failing to distinguish exclusion from a missing required value can let a rule pass with the wrong subjects. A positive guard in `when` or on the left of `and` is local and visible at the read. Inferring presence from implication or an equivalent disjunction would also be sound in some expressions, but would introduce further accepted spellings of the same policy. The typechecker deliberately recognizes only those two guard forms. It makes the same decision for a direct comparison and for a scalar passed to a predicate.

    Nested quantifiers have no separate selection clause. To allow an absent port but require every present port to be positive, write `forall c: Container where (not (has(c.port) and c.port <= 0))`. To require a port on every container, use `forall c: Container where (has(c.port) and c.port > 0)`. Implication remains available for conditions on required data.
