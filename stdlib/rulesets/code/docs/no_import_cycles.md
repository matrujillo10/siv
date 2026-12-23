# `arch.no_import_cycles`

Modules must not import each other in a cycle, directly (`a` imports `b` imports `a`) or through other modules.

## Parameters

None.

## What it decides

One finding per module that can reach itself through `Module.imports`, so a two-module cycle yields two
findings (one per module) and the message names the cycle. Baselines (ADR-013) track each module separately.

It is written `for m: Module forbid m.reaches(m, via: imports)` rather than `assert acyclic(imports)`: the two
mean the same, but the global form yields a single finding on the `__system__` marker, while the `for` form
yields one finding per module on a cycle, each with a file and line that a baseline can track.

## Limits

* `Module.imports` is one edge per module pair, whatever the import form (`import a.b`, `from a import b`),
  and includes imports inside functions; a cycle that only exists at run time is not seen.
* A Python package (`__init__`) is a module: `pkg/__init__.py` re-exporting `pkg.a` while `pkg.a` imports
  `pkg` is a cycle between two modules, and is reported.
* Only modules defined in the scope take part; external packages are not endpoints.
