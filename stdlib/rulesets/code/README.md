# `siv-stdlib-code`

Starter architecture rules over source-code structure, read from SCIP indexes by
[`siv-extract-scip`](../../scip/README.md) (Python, TypeScript and Go). Metamodel `CodeGraph`
(`metamodel.siv`), rule family `arch.*`.

| rule | what it forbids | parameters |
|---|---|---|
| [`arch.layer_isolation`](docs/layer_isolation.md) | a module of `layer` importing a module of a forbidden layer | `layer`, `forbidden_1..4` |
| [`arch.layer_calls`](docs/layer_calls.md) | a function of `layer` referencing a function of a forbidden layer | `layer`, `forbidden_1..4` |
| [`arch.no_import_cycles`](docs/no_import_cycles.md) | modules that import each other in a cycle | none |
| [`arch.forbidden_external_imports`](docs/forbidden_external_imports.md) | a module of `layer` importing a forbidden external package | `layer`, `forbidden_1..4` |
| [`arch.ports_have_implementations`](docs/ports_have_implementations.md) | an interface of the ports layer that nothing implements | `ports` |

A **layer** is a *namespace*: a module-name prefix ending at a segment boundary (`orderdesk.domain` for Python,
`src/domain` for TypeScript, `example.com/shop/domain` for Go). The extractor represents those prefixes
as `Namespace` entities with `Namespace.contains(Module)` links. The rules use these links so that
`orderdesk.domain` includes `orderdesk.domain.orders` and excludes `orderdesk.domainExtra`.
A bare `starts_with` test would select both. A `use` appears once per rule in a ruleset, hence the four `forbidden_*` slots (an unused
slot is `""`, which is explicitly guarded as inactive).

`layer`, `forbidden_1` and `ports` are **required** parameters (no placeholder defaults, so a project cannot
accidentally pass vacuously against generic names like `"domain"`). The extra slots `forbidden_2..4` default to `""`
(inactive slots: `""` is explicitly guarded so it never matches an empty `Namespace.name` or an `ExternalModule`
with an empty `package` or `name`). Every project sets its real namespace prefixes and forbidden packages in
`siv/ruleset.siv`; L2 certification exercises the rules using the fixture namespaces declared under `[l2.params]`
in [`siv.ruleset.toml`](siv.ruleset.toml).

> **Migration note (from earlier builds with secondary defaults):** earlier builds defaulted `forbidden_2` to
> `"infrastructure"` in `arch.layer_isolation` / `arch.layer_calls`, and defaulted `forbidden_2 = "boto3"` /
> `forbidden_3 = "SQLAlchemy"` in `arch.forbidden_external_imports`. Because those implicit defaults were removed,
> any existing `use` call that omitted `forbidden_2` or `forbidden_3` will no longer forbid them unless you pass
> them explicitly in `siv/ruleset.siv`. Audit your `siv/ruleset.siv` and make every intended prohibition explicit
> **before** regenerating or pruning baselines.

## Using it

1. Produce the indexes in CI from the revision under test (`scip-python index . --project-name <pkg> --output
   index.scip`, `scip-typescript index`, `scip-go`), one directory per service.
   [Build the SCIP companion](../../scip/README.md#using-it) beside `siv` and import the three packages.
2. `siv/deps.toml`:

   ```toml
   [rulesets]
   siv-stdlib-code = { path = "<stdlib>/rulesets/code" }
   [presets]
   siv-stdlib-code-preset = { path = "<stdlib>/presets/code" }
   [extractors]
   siv-extract-scip = { path = "<stdlib>/scip" }
   ```

3. `siv/runtime.toml`: `[extractors.siv-extract-scip]` with `targets = ["<dir holding index.scip>"]` and
   `trusted = true` when the path lies outside the project.
4. `siv/binder.siv`: `binder app { import preset "siv-stdlib-code-preset" }`.
5. `siv/ruleset.siv`: `use arch.layer_isolation(layer: "app.domain", forbidden_1: "app.adapters")`, ...

A complete, runnable project with intentional violations and a documented exception is
[`stdlib/examples/code`](../../examples/code/README.md).

## What a verdict covers

The rules are exact over the extracted facts (`declarative_exact`) and the facts have the extractor's declared
blind spots, which the report lists under every rule: indexes must be fresh (staleness is not detected), and
**`calls` over-approximates** (a SCIP reference is not a call site). Only `arch.layer_calls` reads `calls`; its
page says what that means for a finding. `arch.ports_have_implementations` depends on what the indexer records as
an implementation (its page lists it per language). A layer name that matches nothing makes a rule evaluate zero
tuples: `siv run` shows `PASS (0 tuples evaluated)`. Check the count and test a known violation.

## Certification

`siv certify stdlib/rulesets/code` (on a copy outside the repository: it writes artifacts) certifies the package:
`l2/scenarios/` scenarios plus Z3-synthesised worlds cross-checked against the SQL oracle.
`siv check --strict` over a project that uses it passes L0/L1.
