# Python middleware entry points

This example checks a convention observed in [Starlette's middleware](https://github.com/Kludex/starlette/tree/a82d6354056b4a4e6454d95868677077b7fbb60d/starlette/middleware).
An ASGI server supplies a scope, a receiver and a sender in that order. A
wrapper that swaps the last two parameters could call the wrong function.
The local rule requires a direct `async def __call__(self, scope, receive, send)`
with no required keyword-only arguments.

The extractor uses Python's standard-library AST. It emits a fact for each
top-level class, including classes with no `__call__`. The binder selects
names ending in `Middleware`, except the configuration class named exactly
`Middleware`. The rule evaluates the declared signature of each selected
class. A missing method therefore produces a finding at the class definition.

The extractor emits each class name as written. The [binder](siv/binder.siv)
owns the convention `ends_with(name, "Middleware") and name != "Middleware"`.
A consumer can change which classes count as wrappers without re-extracting
the Python source.

## Run the synthetic case

[Build this checkout’s CLI and put it first on PATH](../README.md#select-the-source-cli).

From the SIV repository root, put `siv`, `python3` (3.12 tested) and `z3`
(4.15.4 tested) on PATH. No application packages are needed.

```sh
python3 examples/field/python/run.py
```

The script creates a temporary project and runs `siv check --strict`,
`siv certify` for both packages, then `siv run --format json --profile`.
Expect a certified extractor with four facts and a certified rule with
four scenarios. The final run deliberately fails on two of three wrappers,
`SyncMiddleware` and `MissingMiddleware`. The script exits zero only when
the checks match its expectations.

## Replay the upstream case

Supply a local Git repository containing the pinned commit. For a fresh
copy, fetch that commit into a temporary repository.

```sh
repo=$(mktemp -d)
git -C "$repo" init -q
git -C "$repo" fetch --depth=1 https://github.com/Kludex/starlette.git a82d6354056b4a4e6454d95868677077b7fbb60d
python3 examples/field/python/run.py --starlette "$repo"
```

The script reads the commit with Git, copies only the middleware Python
sources into a temporary project, and makes all edits there. It never
imports Starlette or modifies the supplied repository. The pinned tree has
13 files and 24 top-level classes, of which 12 match the binder.

| Run | Files re-extracted | Wrappers checked | Result |
|---|---:|---:|---|
| Cold | 13 | 12 | PASS |
| Warm | 0 | 12 | PASS |
| Swap receive and send in HTTPSRedirectMiddleware | 1 | 12 | FAIL at `middleware/httpsredirect.py:10` |
| Repeat with `--no-cache` | 13 | 12 | Same subject and location |
| Restore the original bytes | 1 | 12 | PASS |

## Limits

This is a syntactic convention for this directory. ASGI applications can
legitimately use different parameter names or inherited methods. Renaming
a class can change whether it is selected. The check cannot establish how
decorators, descriptors or dynamic method assignment affect dispatch, or
whether a method awaits the right messages. It assumes unique top-level
class names per file. The script pins file and subject counts for this
revision so that an unexpectedly empty selection cannot pass the example.
