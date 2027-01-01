# Keep profiling imports out of the Go router

Importing `expvar` or `net/http/pprof` registers handlers on Go's default HTTP
mux during initialization. Even a blank import has this effect.
[chi v5.2.1](https://github.com/go-chi/chi/blob/71307f9b7e4e9527638bc951c42b782cd1560331/middleware/profiler.go)
keeps those imports in its middleware package. This example turns that
observed boundary into a local rule for the two packages.

The extractor uses Go's standard `go/parser` to emit direct imports. Each
identity combines the project-relative filename, unquoted import path and
occurrence of that path in the file. The binder maps every import. The rule
checks imports outside `middleware` and rejects either profiling package.

## Run the synthetic case

[Build this checkout’s CLI and put it first on PATH](../README.md#select-the-source-cli).

From the SIV repository root, put `siv`, `z3`, `python3` and the Go toolchain
(`go` 1.20 or newer) on PATH. The script builds the extractor in a temporary
project, runs `siv check --strict` and `siv certify` for both packages, and
checks the JSON verdict from `siv run --profile`.

```sh
python3 examples/field/go/run.py
```

The extractor fixture exercises an alias and a blank import. Expect one
violation at `source/routes.go:5`. The script exits zero when the expected
failure, subject, location and counts match.

## Replay the upstream case

Use an existing Git repository containing the pinned commit or fetch a
temporary copy.

```sh
repo=$(mktemp -d)
git -C "$repo" init -q
git -C "$repo" fetch --depth=1 https://github.com/go-chi/chi.git 71307f9b7e4e9527638bc951c42b782cd1560331
python3 examples/field/go/run.py --chi "$repo"
```

The script reads Git blobs from the pinned tree and changes only a temporary
copy. It selects the 36 non-test Go files directly in the root and
`middleware/` directories. The original 113 imports include 18 in the core.

| Run | Files re-extracted | Core imports evaluated | Expected result |
|---|---:|---:|---|
| Cold | 36 | 18 | PASS |
| Warm | 0 | 18 | PASS |
| Add a blank import of `net/http/pprof` to the core | 1 | 19 | FAIL at `source/chain.go:3` |
| Repeat with `--no-cache` | 36 | 19 | Same finding |
| Restore the original bytes | 1 | 18 | PASS |

## Limits

The check uses package names, so two unrelated packages named `middleware`
would receive the same treatment. It parses all selected files regardless
of build constraints. It does no type checking, transitive dependency
analysis or runtime inspection. It never builds or executes chi.
