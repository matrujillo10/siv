# A Go API can break while its argument count stays the same

A caller declares an interface with a `HandlerFunc` method whose third
parameter has the named type `http.HandlerFunc`. Replacing that parameter
with `func(http.ResponseWriter, *http.Request)` keeps all three parameters.
The resulting method no longer implements the interface. The driver
compiles a small client with Go to verify both outcomes independently.

The [example policy](policy/rules.siv) checks three things about exported
methods on `*Router`.

- `api.limit` permits at most two arguments. An explicit baseline accepts
  existing methods up to their original count.
- `api.compatible` compares parameter and result types to the PR base.
- `api.preserve` requires the previous methods to remain available.

## Run the local case

Use a matching source build of SIV, Git, Z3, Python 3.12 and Go 1.20+.
From the SIV checkout, run

```sh
cargo build --locked -p siv-cli
export PATH="$PWD/target/debug:$PATH"
python3 examples/field/go-api/run.py
```

The driver uses temporary files and local Git commits. It certifies the
extractor and policy, freezes the existing argument count, then stages
the incompatible change. It restores the original source and removes the
baseline in the working tree only. The staged check still sees the indexed
baseline and the broken method. The driver exits zero if all checks agree.

## Replay against HttpRouter

The driver reads three Go files from the pinned
[HttpRouter source](https://github.com/julienschmidt/httprouter/blob/484018016424d215c0b87c42f4c9b57d980fbd00/router.go#L356)
using Git. It changes only a disposable copy. To use a fresh repository, run

```sh
repo=$(mktemp -d)
git -C "$repo" init -q
git -C "$repo" fetch --depth=1 https://github.com/julienschmidt/httprouter.git 484018016424d215c0b87c42f4c9b57d980fbd00
python3 examples/field/go-api/run.py --httprouter "$repo"
```

Expect 13 methods and three baselined counts in each run. The signature
rule passes on the original, fails on the edit, passes after the local
repair and fails on the staged version. Both failures identify
`Router.HandlerFunc` at `src/router.go:356`.

## Scope

The [Go extractor](extractor/main.go) uses `go/parser` for one `router.go`
per snapshot. It pairs methods by receiver and name, expands grouped
parameters, drops parameter names and prints type expressions with
`go/printer`. A rename appears as removal and addition. This is a source
comparison. Import aliases, type aliases, build tags, methods in other files
and promoted methods can change what Go sees. Keep compiler checks in CI.
