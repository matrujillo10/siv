# `arch.layer_calls`

Functions of one layer must not reference functions of the forbidden layers: "the domain does not call the
adapters". It catches what `arch.layer_isolation` cannot: a call through an object whose class was never imported
(a repository received through a parameter annotated with an adapter type, a function reached through an alias).

## Parameters

Same as [`arch.layer_isolation`](layer_isolation.md): `layer` and `forbidden_1` (required), plus optional
`forbidden_2` .. `forbidden_4` (default `""`, inactive and never matching an empty `Namespace.name`), all
namespaces named by module-name prefix.

Note: `forbidden_2` no longer defaults to `"infrastructure"`. Pass every forbidden layer explicitly in `siv/ruleset.siv` before regenerating or pruning baselines.

```siv
use arch.layer_calls(layer: "orderdesk.domain", forbidden_1: "orderdesk.adapters", forbidden_2: "orderdesk.api")
```

## What it decides

One finding per `(caller, callee)` pair where the caller is defined (`Module.defines_function`, methods included)
in a module of `layer` and the callee in a module of a forbidden layer. The finding points at the first reference
inside the caller.

## Over-approximation (declared by the extractor)

`Function.calls` is a SCIP **reference** to a function inside another function's body, not a call site. SCIP does
not tell `f()` from passing `f` as a value or from annotating with it, so this rule **over-approximates**: it can
flag a mention that is not a call. It never misses a reference the indexer resolves, but:

* references outside any function body (module-level statements, class bodies) belong to no function and are
  not seen;
* a call through an interface or protocol targets the interface method (which lives in the interface's
  module): the implementation is not reached, which is what makes ports-and-adapters code pass;
* dynamic dispatch, reflection and decorators are visible only as far as the indexer resolves them.

Treat a finding as "this function references that function", then read the line.

## Vacuous pass and exceptions

As for `arch.layer_isolation`: a `layer` with no calls evaluates zero tuples (`PASS (0 entities evaluated)`,
`NO_EVIDENCE` with `--strict-coverage`). An exception selects the function (`bind legacy_export: code.Function
where qualified_name == "pkg.mod:fn" as CodeGraph.Function`, then `except arch.layer_calls for legacy_export`).
