# `arch.layer_isolation`

Modules of one layer must not import modules of the forbidden layers: "the domain does not import the
adapters".

## Parameters

| parameter | default | meaning |
|---|---|---|
| `layer` | *(required)* | the layer whose imports are checked |
| `forbidden_1` | *(required)* | a layer `layer` must not import |
| `forbidden_2`, `forbidden_3`, `forbidden_4` | `""` | optional additional forbidden layers (`""` is inactive and never matches an empty `Namespace.name`) |

Note: `forbidden_2` no longer defaults to `"infrastructure"`. Pass every forbidden layer explicitly in `siv/ruleset.siv` before regenerating or pruning baselines.

A layer is a **namespace**: a module-name prefix ending at a segment boundary, written as the indexer names
modules (`orderdesk.domain` for Python, `src/domain` for TypeScript, `example.com/shop/domain` for Go). A module
is in the layer when its name is the prefix or starts with it at a segment boundary: `orderdesk.domain.models`
is in `orderdesk.domain`; `orderdesk.domainx` is not. Layers must not overlap: if `forbidden_1` contains
`layer`, every module of the layer violates the rule by importing a sibling.

A ruleset may `use` a rule once, so one `use` states one layer and up to four forbidden layers.

```siv
use arch.layer_isolation(layer: "orderdesk.domain", forbidden_1: "orderdesk.adapters", forbidden_2: "orderdesk.api")
```

## What it decides

One finding per `(importing module, imported module)` pair where the importer is in `layer` and the imported
module is in a forbidden layer. The finding points at the importing module's file (line 1: the extractor
records a module at its first line) and its tuple is the two module IDs, which survive refactors that keep the
module names (baselines, ADR-013).

`Module.imports` comes from SCIP references to a module symbol at an import statement, so imports the indexer
does not resolve (dynamic `importlib`, `__import__`) are not seen.

## When it passes vacuously

If `layer` matches no module that imports anything (a typo such as `orderdesk.domian`), the rule evaluates zero
tuples. `siv run` reports `PASS (0 entities evaluated)` and `siv run --strict-coverage` reports `NO_EVIDENCE`.
Run CI with `--strict-coverage` so a misspelt layer cannot hide.

## Exceptions

A module can be excepted through a binding that selects it (`siv/binder.siv`: `bind legacy: code.Module where
name == "..." as CodeGraph.Module`, `siv/exceptions.siv`: `except arch.layer_isolation for legacy because "..."`).
The excepted module is removed from this rule's universe, as importer and as imported module.
