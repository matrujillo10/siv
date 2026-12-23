# `topology-json-extractor`

Zero-dependency reference `per_file` extractor using Python's standard library (`json`) and the vendored [`siv_extractor.py`](src/siv_extractor.py) SDK. No `pip install` is required.

It reads JSON service topology files containing either a single object or a top-level array of objects and emits pure `topology` Fact IR (`topology.Deployment`, `topology.Service`, `topology.Ingress`, `topology.Service.fronts`, `topology.Ingress.exposes`).

## Input shape

Each object with `"kind"` in `Deployment`, `Service`, or `Ingress` is extracted:

- `name` (required string; top-level or `metadata.name`)
- `tier` (optional string; top-level or `spec.tier`)
- `timeout_ms` (optional scalar; top-level or `spec.timeout_ms`, passed through with its JSON type so the host reports non-integers as data-quality errors against schema `Int`)
- `fronts` (optional string or array of strings on `Service`; top-level or `spec.fronts`)
- `exposes` (optional string or array of strings on `Ingress`; top-level or `spec.exposes`)

Objects with no `kind` or any other `kind` are ignored. Duplicate keys, non-finite numbers (`NaN`, `Infinity`), malformed JSON, missing `name`, and wrong field types fail closed with `error: <file>:<line>: <message>` on stderr and nothing on stdout.

## Tests

```bash
python3 -m unittest discover -s examples/golden-set/extractors/topology-json-extractor/src -v
```

To certify against the L2 fixtures without writing artifacts into the repo:

```bash
siv test-l2 --project "$(mktemp -d)" examples/golden-set/extractors/topology-json-extractor
```
