# Python API checks across revisions

A pull request can break callers by adding a required keyword argument.
A developer may fix the change locally and forget to stage the fix. This
walkthrough verifies the working tree and index separately against the
same reference commit.

The [extractor](extractor/extract.py) reads Python syntax on both sides
of the comparison. It pairs top-level functions by relative module path
and name. Moving a declaration within its file preserves its identity.
A signature changes when its arguments, async status or return hint change.
The [policy](policy/rules.siv) checks three properties.

| Rule | Subjects | Failure |
|---|---|---|
| `api.required_inputs` | Changed, paired signatures | The number of required arguments increases |
| `api.return_hint` | Paired functions that previously had a return annotation | The return annotation disappears |
| `api.removal` | Previously present public functions | No current function has the same key |

## Try the synthetic fixture

[Build this checkout’s CLI and put it first on PATH](../README.md#select-the-source-cli).

From the SIV repository root, put `siv`, Git, Python 3.12 and Z3 on PATH.

```sh
python3 examples/field/python-api/run.py
```

Before initializing Git the driver runs `siv test --integration`. In the
[keyword case](siv/integration/required-keyword.toml), only `lookup` gains
a required input. The [deletion case](siv/integration/deleted-module.toml)
expects the old function ID when the entire module disappears. Both cases
use the real consumer configuration. To try just these cases, run
`siv --project examples/field/python-api test --integration`.

The driver then creates a temporary Git project. It runs `siv check --strict`,
certifies the extractor and policy separately, and verifies six cases.
The [extractor fixture](extractor/l2/fixtures/signatures/) contains a
changed pair, an unchanged pair, an addition and a removal. The
[policy scenarios](policy/l2/scenarios/api.siv) exercise the expected
outcomes independently of extraction.

| Candidate | Expected result |
|---|---|
| Original source | PASS |
| Local fix making the new keyword optional | PASS |
| Staged change requiring the keyword | FAIL on `api.required_inputs` |
| Return annotation removed | FAIL on `api.return_hint` |
| Public function made private | FAIL on `api.removal` at the previous declaration |
| Only blank lines added | PASS with zero changed signatures |

The [configuration](siv/runtime.toml) uses `against = "origin/main"`.
Set this to your PR target and fetch enough history for Git to find the
merge base. Comparing a clean CI checkout with its own HEAD misses every
committed change.

The driver creates a local `origin/main` tracking ref in its temporary
repository to exercise this configuration offline. It runs `siv run` on
working files and `siv run --staged` while the local fix remains unstaged.
It checks exit codes, base revision, file count, rule coverage and exact
finding IDs and lines. A successful script run includes all three expected
failures.

## Replay on local upstream sources

Supply an existing Git repository containing the specified commit. The
driver reads only the tracked Python files under the selected directory,
copies them to the temporary project and makes all edits there. It neither
fetches nor imports application code. Local modifications in the supplied
checkout are ignored.

```sh
python3 examples/field/python-api/run.py --starlette /path/to/starlette
python3 examples/field/python-api/run.py --flask /path/to/flask
```

| Reference | Source subtree | Files | Paired functions with a return annotation before edits |
|---|---|---:|---:|
| [Starlette a82d635](https://github.com/Kludex/starlette/tree/a82d6354056b4a4e6454d95868677077b7fbb60d) | `starlette/` | 36 | 16 |
| [Flask 49943b5](https://github.com/pallets/flask/tree/49943b5a94413a530761350f04e896f76e8d620e) | `src/flask/` | 24 | 42 |

## Limits

Here a public function is a top-level `def` or `async def` whose name and
module path components do not start with an underscore. The extractor
skips overload declarations and rejects duplicate keys. It omits methods,
re-exports and private modules, including `__init__.py`. Moving a function
to another module or renaming it produces a deletion and an addition.

Required arguments include positional parameters without defaults and
required keyword-only parameters. A count alone misses substitutions
and parameter reordering. An annotation can change type and still be
present. Decorators and runtime dispatch may change the effective contract.
The examples express illustrative policies maintained in SIV.
