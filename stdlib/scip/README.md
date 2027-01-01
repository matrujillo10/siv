# `siv-extract-scip`

The `siv-stdlib` **`Code`** extractor is a Rust companion binary that turns
[SCIP](https://github.com/scip-code/scip) indexes produced by `scip-python`, `scip-typescript` and `scip-go`
into `Module`, `Namespace`, `Function` and `Type` facts with `calls`, `imports`, `implements` and related relations.
The starter ruleset over these facts is [`stdlib/rulesets/code`](../rulesets/code/README.md).

It does **not** run an indexer and never reads source files. Its only inputs are the `.scip` files the host
lists in the payload, so the host's cache key covers everything the facts depend on.

This directory is both the Cargo package (binary `siv-extract-scip`) and the siv extractor package
(`siv.extractor.toml`, `schema.siv`, `l2/fixtures/`). Decoding uses the official
[`scip`](https://crates.io/crates/scip) crate (Sourcegraph's Rust bindings, `protobuf` 3.7.2) and its
symbol parser; nothing about the wire format or the symbol grammar is hand-written.

## Using it

From the SIV repository root, build the CLI and its companion together.
SIV requires a regular `siv-extract-scip` executable beside the physical
`siv` binary. A symlink or another copy elsewhere on PATH will not work.

```bash
cargo build --locked --target-dir target -p siv-cli -p siv-extract-scip
export PATH="$PWD/target/debug:$PATH"
```

`siv/deps.toml`:

```toml
[extractors]
siv-extract-scip = { path = "<path to stdlib/scip>" }
```

`siv/runtime.toml` (`trusted = true` is required when the package lives outside the project repository):

```toml
[extractors.siv-extract-scip]
targets = ["services/billing", "services/gateway"]   # directories containing the indexes
trusted = true

[extractors.siv-extract-scip.options]                # all optional
# source_root = "."          # see "Mapping documents into the project"
# external_imports = false   # no ExternalModule / imports_external facts
```

Produce the indexes in CI, from the same revision as the sources, and place each `.scip` in the directory it
was generated in (`scip-python index . --project-name <pkg> --output index.scip`,
`scip-typescript index --output index.scip`, `scip-go --output index.scip`). Any `*.scip` file below a
target is read.

## Scope design: why `per_target`, and what `source_file` is

The host attributes every fact to a scope by its `source_file` (`siv-store`, `attribute_source_file`):

* `per_file`: `source_file` must equal (or be a unique component-wise suffix/prefix of) a scope's file. A fact
  about `shop/orders.py` could only belong to the scope of `index.scip` if `source_file` were the index
  itself: every finding would then point at `index.scip:<line>`, which is not where the code is.
* `per_target`: `source_file` must lie under the scope's directory. Facts can point at the real sources.

So the extractor declares `cache_scope = "per_target"` and `file_patterns = ["**/*.scip"]`. The consequences
are deliberate:

* The cache hash of a scope covers exactly the `.scip` files below the target (the extractor reads nothing
  else), so a new index re-extracts the scope and nothing else does. The sources themselves are *not* part of
  the key: **an index older than its sources produces stale facts and is not detected.** Regenerate indexes in
  the same CI job that runs `siv`.
* One scope holds all indexes below a target and they are resolved together: a symbol defined in one index
  and referenced from another (a monorepo with one index per package) links up. A definition in *another*
  scope is external from this scope's point of view. Put indexes that must link into one target.
* When multiple independent targets are extracted in one batch (cold or `--no-cache` runs), each target emits
  its facts under its own scope (`Emitter::scope(&target.scope_key)`): shared entities with identical type
  and attributes (such as `code.ExternalModule` `typing` imported by two Python services) preserve each
  target's authentic `(source_file, line)` so cold, incremental, and `--no-cache` runs agree and removing
  one target leaves the surviving target's facts intact, while differing type or attributes across targets
  still fails closed as a semantic conflict.
* Every document must resolve **inside the scope directory**, else the run fails (otherwise the host would
  fail with `UnattributableFact`, or worse, attribute the facts to another scope).
* The extractor exits 1 for a `per_file` payload or a target that is not a directory.

Facts are emitted with `source_file` = the indexed source (`services/billing/billing/models.py`) and `line` =
the 1-based line (SCIP is 0-based) of the definition, or of the reference for relations. Lines are the only
position used; columns are only compared with columns of the same document, so `position_encoding`
(UTF-8/UTF-16/UTF-32) never needs converting.

### Mapping documents into the project

`Document.relative_path` is relative to the directory the indexer ran in. That directory is taken to be **the
directory containing the `.scip` file** (override with the `source_root` option, a project-relative
directory). Each document path is mapped to a project-relative `/` path; a path that is empty, absolute, drive
or `\`-qualified, or contains `..` fails the run naming the index.

`Metadata.project_root` (a `file://` URI of the machine that indexed) is checked against the payload's
`project_root` when they can be compared:

| declared root | result |
|---|---|
| equals the resolved base directory | accepted |
| inside this project but a different directory | **error**: the documents would be attributed to the wrong files; move the index or set `source_root` |
| an ancestor of this project | **error**: the document paths are relative to a directory outside the project |
| elsewhere on disk (the CI machine) | accepted: it cannot be verified |
| not a `file://` URI | **error** (an empty root is tolerated) |

## Facts

Metamodel `code` (`schema.siv`). Entity types are `code.<Name>`; **relations are emitted under their canonical
name `code.<Receiver>.<relation>`** (`code.Function.calls`), exactly as a binder writes them
(`bind relation code.Function.calls as CodeGraph.Function.calls`). The host matches a raw relation by that name:
before this was qualified the extractor emitted `Function.calls`, and a `bind relation code.Function.calls` then
projected nothing, so a rule such as "no calls from layer A to layer B" passed over zero edges. Every relation
below carries the `code.` prefix on the wire; tables abbreviate it.

| Entity | Attributes | `source_file`, `line` |
|---|---|---|
| `Module` | `name`, `language`, `package` | the document (Go: the first file of the package), 1 |
| `Function` | `name`, `qualified_name`, `language`, `kind` (`function`\|`method`\|`constructor`), `abstract`, `extent` | the definition |
| `Type` | `name`, `qualified_name`, `language`, `kind` (`class`\|`interface`\|`struct`\|`enum`\|`type_alias`\|`other`) | the definition |
| `ExternalModule` | `name`, `language`, `package` | first import of it |
| `Namespace` | `name`, `language`, `package` | the first module it contains (smallest file, then line), 1 |

A **module** is a Python module (`shop.orders`), a TypeScript file (`src/orders.ts`) or a Go package
(`example.com/shop/orders`). A `Function` covers functions, methods, constructors and interface method
declarations (`abstract = true`: an `AbstractMethod`/`MethodSpecification`/… kind, or a method of an
interface/protocol). `qualified_name` is `<module name>:<Owner.member>` (`shop.orders:OrderService.place`).

| Relation | Meaning |
|---|---|
| `Namespace.contains(Module)` | the module's name is the namespace's name or starts with it at a segment boundary (see below) |
| `Module.imports(Module)` | the module imports another module defined in the scope |
| `Module.imports_external(ExternalModule)` | the module imports a module of a package no index of the scope defines (`typing`, `fmt`, `@types/node` `fs`) |
| `Module.defines_function(Function)` / `Module.defines_type(Type)` | containment (methods included) |
| `Type.has_method(Function)` | a method of its type |
| `Type.implements(Type)` | `SymbolInformation.relationships[].is_implementation` between two types: interface implementation, base class, abstract class |
| `Function.overrides(Function)` | the same relationship between two methods (implementation → interface/base method) |
| `Function.calls(Function)` | a reference to a function inside the function's body |
| `Function.uses_type(Type)` | a reference to a type inside the function (a Python `Cls(...)` is a reference to the class, so it is a `uses_type`, not a `calls`) |

A **namespace** is a prefix of a module name ending at a segment boundary, the whole name included:
`shop.domain.orders` is under `shop`, `shop.domain` and `shop.domain.orders`; `src/domain/order.ts` under `src`,
`src/domain` and `src/domain/order.ts`; the Go package `example.com/shop/store` under `example.com`,
`example.com/shop` and itself. Separators are `.` for Python and `/` for TypeScript and Go; `shop.dom` is not a
prefix of `shop.domain`. Use these namespaces for rules about layers.
A text predicate such as `starts_with(m.name, "shop.dom")` also matches `shop.domain` because it checks a raw prefix.
A namespace lookup respects segment boundaries. The edges are materialised for every prefix, so the fact count grows with
modules times name depth. Namespaces are per `(language, package)`: the same prefix in two packages is two
namespaces, ID `namespace:<language>:<package>:<prefix>`.

A call through an interface targets the **interface method**; reach implementations by following `overrides`
backwards. Relations have one record per `(relation, from, to)`; their `source_file`/`line` is the first
occurrence.

### IDs

`<language>:<package>:<descriptors>` where the descriptors are the SCIP descriptor string of the symbol
(`python:shop:`` `shop.adapters` ``/EmailNotifier#send().`, `go:example.com/ledger:`` `example.com/ledger/store` ``/Memory#Append().`,
`typescript:shop:src/`` `orders.ts` ``/OrderService#place().`). Modules are `<language>:<package>:<module name>`;
external modules are `external:<language>:<package>:<name>`. IDs contain no file, no line and **no package
version**, so they survive line shifts (tested on real indexes), file edits and version bumps, and baselines
keyed by them survive refactors that keep the symbol. A rename or a move to another module changes
the ID, as it should. The `package` is whatever the indexer was told (`--project-name`, `package.json`
`name`, the Go module path).

### Fallbacks when the indexer leaves a field empty

| Field | scip-python 0.6.8 | scip-typescript 0.6.2 | scip-go 0.2.10 | Fallback (deterministic) |
|---|---|---|---|---|
| `SymbolInformation.kind` | unspecified | set | set | descriptor suffix: `#` is a type, `().` a function/method, namespaces a module; a bare term is a function only when the *kind* says so. `Type.kind`: `interface` when the type extends `typing.Protocol`, else `class` (Python); `other` elsewhere |
| `enclosing_range` | set on definitions | set (not on bodiless interface methods) | set (typed form) | the function extends from its definition to the next function/type definition of the document; `Function.extent = "definition_order"` marks it (`"enclosing_range"` normally, `"none"` for a bodiless declaration) |
| `position_encoding` | unspecified | UTF-16 | UTF-8 | not needed (see above) |
| `Import` role | never set | never set | never set | a reference to a *module* symbol is an import (scip-python, scip-typescript and scip-go reference the module/file/package symbol at the import statement); an occurrence with the `Import` role on any symbol imports its owning module |
| range form | `repeated int32` | `repeated int32` | `typed_range` oneof | the typed form wins, else the integer form (3 or 4 elements, validated) |

Call attribution uses the innermost `enclosing_range` that contains the reference; ranges nest (a nested
function wins over its method).

### Imports in detail

A non-definition occurrence of a module-like symbol (Python `` `pkg.mod`/__init__: ``, TypeScript
`` src/`mod.ts`/ ``, Go `` `example.com/shop/pkg`/ ``) is an import. If the longest module path of the symbol is a
module defined in the scope, it is `Module.imports`; if its package is defined in the scope but the module is
not, it is ignored; otherwise it is an `ExternalModule`. A TypeScript ambient module such as `fs`
(`` `fs.d.ts`/`"fs"`/ ``) is named by its unquoted module name and a namespace inside it (`"path"/path/`) is not a
second module. The importing module is the module the document defines; if a document defines zero
modules (import-only files) or more than one (for example, `.d.ts` files with multiple
`declare module` blocks), its imports are not attributed to any module.

## Fail closed

Exit code 1, one `error: <index>: ...` line on stderr naming the project-relative `.scip` file, **nothing on
stdout**, for: a file that is not valid protobuf (corrupt or truncated mid-message), an empty file or one
without metadata, an unsupported `Metadata.version`, a document outside the project/scope (above), an
invalid occurrence range, a symbol the `scip` crate cannot parse, a *definition* of a symbol of another
indexer (`scip-java`, ...), an unknown option, a payload that is not a `per_target` scope. One bad index fails
the whole run; there is no partial output.

A SCIP file cut off exactly *between* two top-level messages is a valid, shorter index: the format has no
trailer or checksum, so this cannot be detected. Produce the index atomically in CI.

A definition whose module no document defines (scip-python files some decorated definitions, such as a
`functools.singledispatch` registration, under the decorator's module) is not extracted; found on a real 17 MB
index of `pip` and listed under the blind spots.

## Blind spots

Declared in `siv.extractor.toml` (`blind_spots`) and repeated here:

* Indexes must be fresh and are trusted; sources are never read, staleness is not detected.
* Only `scip-python`, `scip-typescript`, `scip-go` symbols are modelled.
* `calls`/`uses_type` over-approximate: SCIP does not tell a call from a mention (passing a function, a type
  annotation).
* References outside every function body (module-level statements, class bodies, global initialisers) are
  attributed to no function, e.g. `if __name__ == "__main__": main()` is not a call of `main`.
* Without `enclosing_range` the definition-order fallback can misattribute trailing module-level code to the
  last function (`extent = "definition_order"`).
* Interface/protocol dispatch resolves to the interface method; implementations are reached through `overrides`.
* Symbols no index of the scope defines (third-party packages, the standard library, other scopes) are never
  endpoints; only imported modules are kept, as `ExternalModule`.
* A term whose kind is unspecified is not a function (a Go interface method needs scip-go's kind).
* scip-python 0.6.8 names a function nested in a method as a member of the class (`InvoiceService#to_money().`);
  that is what the index says, and it is extracted as such.
* A definition whose module no document defines (for example, `functools.singledispatch` registrations
  filed under the decorator's module by `scip-python`) is not extracted.
* Imports in a document that defines zero modules or more than one module are not attributed to any
  module.
* Dynamic dispatch, reflection, decorators and generated code are visible only as far as the indexer resolves
  them.

## Real fixtures and certification

`l2/fixtures/` pairs sources with indexes derived from the tools below. The extractor reads symbols and relations from these fixtures
(`siv certify stdlib/scip` certifies the extractor on them; run it on a copy outside the repository because it
writes artifacts):

| fixture | content | indexer |
|---|---|---|
| `small/input` | Python `shop` (protocol, 2 implementations, calls, imports) | scip-python 0.6.8 |
| `medium/input` | TypeScript `shop` (interfaces, classes, constructors, `fs`/`path`) | scip-typescript 0.6.2 (TypeScript 6.0.3) |
| `large/input` | three services in one scope: `billing-py` (scip-python), `gateway-ts` (scip-typescript, abstract class, `http`), `ledger-go` (scip-go 0.2.10, two-file package, implicit interface implementation, `fmt`/`sync`) | all three |

The Python indexes in `small`, `large/billing-py` and Orderdesk omit external symbol documentation,
including signature help. Identifiers (including entries labeled `python-stdlib 3.11`), internal
documentation and relationships remain. Raw indexer output may
contain that text again. Never copy it directly into the fixtures.

`stdlib/scip/fixture_indexes.py` checks the source files, capture hashes by path and
the projected bytes. L2 also checks the exact extractor output before replacing any file.
Unknown bytes, including another Go map order, require review against the sources, symbols,
documentation and facts before updating the pins. Matching facts alone cannot detect restored
documentation. Use Python 3.10+, an exclusive checkout with stable sources and a free work path.
Replacement is atomic per file. After interruption inspect the work path and check every output
before use. Re-running with verified inputs repairs missing or stale files.

Run [`l2/regenerate.sh`](l2/regenerate.sh) in a disposable copy with the indexers on `PATH`, npm
and `siv-extract-scip` (or pass its path as the first argument). The script stops if
`/tmp/siv-scip-fixtures` exists. It copies the inputs there to stabilize `project_root`, then
installs the locked dependencies in both temporary TypeScript projects. This may need network access.
It verifies all five indexes and three expected fact files before installing changes.

Indexing commands by working directory under `/tmp/siv-scip-fixtures/<size>/input`

```bash
scip-python index . --project-name shop --project-version 1.0.0 --output index.scip          # small
npm ci --no-audit --no-fund && scip-typescript index --output index.scip                      # medium (@types/node 22.20.8)
scip-python index . --project-name billing --project-version 0.3.0 --output index.scip        # large/billing-py
npm ci --no-audit --no-fund && scip-typescript index --output index.scip                      # large/gateway-ts
scip-go --output index.scip                                                                   # large/ledger-go (go 1.26.12)
```

Indexer setup uses `npm i -g @sourcegraph/scip-python@0.6.8 @sourcegraph/scip-typescript@0.6.2` and
`go install github.com/scip-code/scip-go/cmd/scip-go@v0.2.10` (the module moved from `github.com/sourcegraph/scip-go`).
Go map ordering can change index bytes between runs.
`expected.facts.jsonl` is the extractor's own output, reviewed against the sources, and
`tests/real_indexes.rs` pins concrete edges and lines per language. Total fixture size: about 170 KB, the five indexes 75 KB.

## Tests

```bash
cargo test -p siv-extract-scip
```

* `tests/real_indexes.rs`: concrete calls, imports, implements, overrides, external modules and line numbers
  per language over the real indexes, line-shift stability, determinism, options, several scopes.
* `tests/fail_closed.rs`: truncated/garbage/empty index, unsupported version, documents outside the project,
  declared-root mismatches, unsupported indexer, malformed symbols and ranges, bad options and payloads; all
  assert exit 1, an empty stdout and the file named on stderr.
* `tests/synthetic.rs`: behaviour no pinned indexer produces (no `enclosing_range`, `Import` role, explicit
  kind, cross-index links, a definition under an undefined module), built with the `scip` crate. These pin the
  fallbacks above; they are not evidence about real indexers.
* unit tests in `src/` for paths, options, symbols and ranges.
