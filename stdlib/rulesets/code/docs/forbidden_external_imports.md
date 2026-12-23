# `arch.forbidden_external_imports`

Modules of a layer must not import the forbidden third-party or standard-library packages: "the domain does not
import `requests`, `boto3` or `SQLAlchemy`".

## Parameters

| parameter | default | meaning |
|---|---|---|
| `layer` | *(required)* | the layer whose imports are checked (a namespace, as in [`arch.layer_isolation`](layer_isolation.md)) |
| `forbidden_1` | *(required)* | a forbidden package or module |
| `forbidden_2`, `forbidden_3`, `forbidden_4` | `""` | optional additional forbidden packages or modules (`""` is inactive and never matches an empty `package` or `name`) |

Note: `forbidden_2` and `forbidden_3` no longer default to `"boto3"` and `"SQLAlchemy"`. Pass every forbidden package explicitly in `siv/ruleset.siv` before regenerating baselines.

An entry matches an external module when it **equals its `package` or its `name`**, as the indexer reports
them (`siv facts --stats` confirms how many `code.ExternalModule` entities were extracted; to inspect the
exact `name` and `package` strings emitted, check `siv-extract-scip`'s JSONL output or query
`SELECT id, attrs_json FROM raw_entities WHERE fact_type = 'code.ExternalModule'` in `.siv/cache/facts.db`):

| import in the source | external module `name` | `package` |
|---|---|---|
| `import requests` | `requests` | `requests` |
| `from sqlalchemy.orm import Session` | `sqlalchemy.orm` | `SQLAlchemy` |
| `import socket` | `socket` | `python-stdlib` |
| TypeScript `import fs from "fs"` | `fs` | `@types/node` |

So forbid a whole distribution by its **package** name (`SQLAlchemy`, with the distribution's own
capitalisation), and one standard-library or sub-module by its exact **name** (`socket`, `sqlalchemy.orm`).
There is no prefix matching on module names: `sqlalchemy` alone matches `import sqlalchemy` but not
`from sqlalchemy.orm import ...`; list the package instead.

## What it decides

One finding per `(module, external module)` pair with the module in `layer`, at the module's file, line 1.

## Limits

An external module exists only when an index records an import of it (`Module.imports_external`), and the
indexer only resolves packages installed in the environment it ran in: index in the environment that has the
project's dependencies installed, or imports of uninstalled packages are missing. A `layer` that matches no
module that imports anything evaluates zero tuples: `PASS (0 entities evaluated)`, `NO_EVIDENCE` with
`--strict-coverage`. The extractor option `external_imports = false` removes every external fact: the rule then
passes vacuously.
