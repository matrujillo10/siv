# `siv` Python SDK (`sdk/python/`)

Zero-dependency (stdlib only, Python >= 3.10) helpers for writing `siv` extractors.
Vendor the single files you need next to your extractor (`siv_extractor.py`, `siv_scip.py`);
`test_sdk_parity.py` keeps the vendored copies in this repository byte-identical.

| Module | Purpose |
|---|---|
| `siv_extractor.py` | Payload v1 reader, per-file dispatch, Fact IR emission and validation |
| `siv_scip.py` | Binary SCIP index reader (`scip-python`, `scip-typescript`, `scip-go`, `rust-analyzer`, `scip-java`) |
| `siv_astgrep.py` | `ast-grep --json` adapter (Rung 2) |
| `siv_sarif.py` | SARIF 2.1.0 and `semgrep --json` adapter (Rungs 4-5) |

Tests: `python3 -m unittest discover -s sdk/python -p 'test_*.py'` (no tools needed).
Synthetic adapter fixtures: [`fixtures/README.md`](fixtures/README.md).

## `siv_extractor.py`

For a single snapshot, this handler inventories the files selected by the host.
Declare `entity File { path: String }` in the `demo` metamodel. Save the script beside
`siv_extractor.py` and try either stdin payload below.

```python
import sys
from siv_extractor import ExtractionError, run_extractor

def handle_file(ctx, abs_path, rel_path):
    if ctx.options:
        raise ExtractionError("Inventory accepts no options", file=rel_path)
    ctx.entity(id=f"file:{rel_path}", type="demo.File", attrs={"path": rel_path},
               source_file=rel_path, line=1)

if __name__ == "__main__":
    sys.exit(run_extractor(handle_file))
```

`read_payload` reads an ordinary input. `run_extractor` emits a header before
the facts. A temporal producer needs the [paired protocol](../../docs/reference/extractor-contract.md#temporal-inputs)
to read both file lists and label each output row with its snapshot. Omit the
ordinary header in that protocol.

### Extractor stdin payload v1

The host writes ONE JSON object to stdin. For `cache_scope = "per_target"`, each target is a per_target scope with all matched files in `files`; for `cache_scope = "per_file"`, each target is a single file with `files: [path]`:

```json
{"project_root": "/abs/project", "cache_scope": "per_target", "options": {},
 "targets": [{"scope_key": "db/migrations", "path": "/abs/project/db/migrations",
              "files": ["/abs/project/db/migrations/001_init.sql", "/abs/project/db/migrations/002_add.sql"]}]}
```

```json
{"project_root": "/abs/project", "cache_scope": "per_file", "options": {},
 "targets": [{"scope_key": "db/migrations/001_init.sql", "path": "/abs/project/db/migrations/001_init.sql",
              "files": ["/abs/project/db/migrations/001_init.sql"]}]}
```

- `options`: the consumer's `[extractors.<name>.options]` table of `siv/runtime.toml` (`{}` when
  absent), part of the cache key. Available as `ctx.options` (a private deep copy).
- `targets[].files`: sorted absolute paths of exactly the files of the scope (the ones hashed for
  the cache key: `per_file` honours `.gitignore` and skips `.git`, `.siv`, `target` below the
  target root; `per_target` ignores `.gitignore` and skips only `.siv` below the target root unless
  explicitly targeted, preserving `v1` historical selection and single-scope grouping). Read **only**
  these files; do not walk `path` or read sidecar files yourself — `v1` CLI extractors have no
  filesystem sandbox, so reading outside `targets[].files` breaks cache invalidation (edits to
  unlisted files will not bust the cache).
- `read_payload(stream=None) -> Payload` validates strictly and raises `PayloadError` naming the
  field (`invalid payload: targets[0].files[2] must be a string, got int`): bad JSON, trailing data,
  non-object, missing/ill-typed `project_root` (absolute), `cache_scope` (`per_file`|`per_target`),
  `options` (object), `targets` (array of objects with `scope_key`, absolute `path`, `files` = list
  of absolute path strings). Unknown top-level keys are ignored (forward compatibility). Windows
  paths (`C:\proj\a.py`) are accepted.
- `Payload.files()` is the sorted, de-duplicated union of all targets' files.

*(Hosts that predate the `options`/`files` payload fields are rejected by `read_payload`: the SDK
implements the v1 contract only.)*

### `run_extractor(handler, stream=None, out=None, err=None) -> int`

Calls `handler(ctx, abs_path, rel_path)` once per file of `payload.files()` in sorted order, then
writes the Fact IR (header + entities + relations, deterministically sorted, byte-identical
across runs and file orderings) and returns `0`. If anything fails, **nothing is written to
stdout**, a single line `error: <rel_file>:<line>: <message>` goes to stderr and `1` is returned:

- `PayloadError` -> `error: invalid payload: ...`
- `ExtractionError(message, file=None, line=None)` (raise it for input you cannot parse; `file`
  may be absolute and defaults to the file being processed)
- any other exception from the handler -> `error: <file>: unexpected <Type>: <msg>` followed by the
  traceback on stderr. `SystemExit`/`KeyboardInterrupt` propagate.

The host therefore never ingests partial facts as if the extraction were complete.

### Fact validation and `source_file`

`ctx.entity()`, `ctx.relation()` and `ctx.emit(record_dict)` validate every fact like the host
(`siv_ir::fact::FactRecord`: `id`/`type`/`name`/`from`/`to` non-empty strings, `to` a string or a
non-empty list of strings, `attrs` a JSON object, `line` an integer >= 0) and are stricter in two
ways: unknown or missing fields and non-JSON values (`NaN`, sets, ...) raise `ExtractionError`
(the host only warns about unknown fields), and `source_file` must be non-empty.

`source_file` is normalized to a path relative to `project_root` with `/` separators: absolute
paths, `./x`, `a\b.py` and `C:\proj\a.py` (against `project_root = "C:\proj"`) all work. A path that
is empty, names the root itself, escapes it (`../x`) or is on another drive raises
`ExtractionError`. `ctx.rel_path(abs)` applies the same logic to any path.

## `siv_scip.py`

`ScipIndex.load(path, *, source_root=None, column_unit="utf8")` / `ScipIndex.loads(bytes)`.

- Every read is bounds-checked against its enclosing message: truncated or corrupt indexes raise
  `ScipFormatError` (never `IndexError` or garbage), including varints longer than 10 bytes,
  length-prefixed fields overrunning their message, unsupported wire types, invalid UTF-8 and
  ill-formed occurrence ranges.
- **Position encodings.** SCIP ranges are expressed in each document's `position_encoding`
  (UTF-8 bytes, UTF-16 code units or UTF-32 code points). Query methods return columns in
  `column_unit` (`"utf8"` by default = Python `ast` `col_offset`; `"utf16"`, `"utf32"`, or `None`
  for raw columns). Converting needs the line text: the document's embedded `text`, else
  `source_root/<relative_path>`, else the index's `Metadata.project_root`; if none is available
  a `ScipSourceError` is raised instead of returning silently wrong columns. ASCII lines and
  documents already in the target unit need no source. `Unspecified` is treated as UTF-8 (columns
  taken as is); `idx.position_encodings[path]` exposes what the indexer declared.
- Path lookups (`resolve_doc_path`) strip leading `./` with `removeprefix` (a hidden directory like
  `.github/` keeps its dot) and refuse `..`.
- Repeated `Document` entries for the same path (merged indexes) are merged.
- Multi-line occurrences never match single-line span queries.

## `siv_astgrep.py` and `siv_sarif.py`

See `fixtures/README.md` for the synthetic cases. `AstGrepMatch.col`
counts characters (`col_utf8` has bytes); relative `file` values are anchored with `base_dir`;
`SarifFinding.col` is the producer's own 1-based column (ruff: code points); `parse_sarif` /
`parse_semgrep_json` raise `ToolReportedError` when the tool reports a failed run or errors
(findings could be incomplete) unless `allow_tool_errors=True`.
