# Keep complexity from climbing again

Suppose a function scored 15 when the team adopted a limit of 10. A later
PR reduced its score to 12. Can the next PR raise it to 13?

The [two rules](policy/rules.siv) answer different questions.

* `code.limit` tests the current score against 10. For a recorded violation,
  `allow baseline when f.complexity <= baseline.f.complexity` allows the
  same function to stay within its original ceiling of 15.
* `code.progress` compares a paired function with its PR base. If the current
  score exceeds 10 it cannot exceed that previous score. With a base of 12
  the change to 13 **fails**, even though the first rule reports `BASELINED`.

## Run the matrix

[Build this checkout’s CLI and put it first on PATH](../README.md#select-the-source-cli).

From the SIV repository root, with `siv`, Python 3.12, Git and Z3 on PATH:

```sh
python3 examples/field/python-complexity/run.py
```

The [driver](run.py) creates a disposable Git project, checks the policy,
certifies the extractor and rules, and creates the baseline with
`siv baseline freeze --rule code.limit`. It checks the recorded identity
and the ceiling of 15 for `0.complexity` under the file’s top-level `frozen` key in
`siv/baselines/code.limit.json`. The file belongs in version control.

The driver requires `siv check --strict` to pass. Both rules participate in
consistency checks. SIV excludes `code.limit` when checking whether other
rules imply `code.progress` because the limit permits baselines.
[Certification](policy/l2/scenarios/changes.siv) tests both rules before
applying project baselines. For 15 → 12 the raw limit fails and progress
passes. The project run then accepts the remaining debt.

| Previous | Candidate | Limit with ceiling 15 | Progress | Run |
|---:|---:|---|---|---|
| 15 | 12 | BASELINED | PASS | Accept |
| 12 | 11 or 12 | BASELINED | PASS | Accept |
| 12 | 13, 14 or 15 | BASELINED | FAIL | Block |
| 12 | 16 | FAIL | FAIL | Block |
| 12 | 10 | Debt resolved, entry stale | PASS | Block until cleanup by default |
| 10 | 13 with the original entry still present | BASELINED | FAIL | Block |
| 10 | 10 after pruning | PASS | PASS | Accept |

`freeze --allow-grow` cannot raise the existing ceiling to 16. Even an
explicit fingerprint exception for `code.limit` at 16 leaves the original
ceiling intact and `code.progress` still blocks the regression.

A new function at 11 has no recorded permission. Deleting the recorded function
leaves a stale entry, just like improving it to 10. The driver checks
both the default failure and the explicit `--allow-stale` result for
resolved debt. It then simulates a project that retained the stale file
and checks 10 → 13 with and without cache. Finally `siv baseline prune
--rule code.limit` removes the last stale entry and its file.

The [configuration](siv/runtime.toml) uses `against = "origin/main"`.
Set this to your PR target and make sure CI has its merge base. Comparing
a clean CI checkout with its own HEAD misses every committed change.
The driver advances a local `origin/main` tracking ref in the temporary
project after each simulated merge. It stages 13, fixes the working tree to 12,
then removes the working copy of the baseline. `siv run --staged` must
still read **both** the score of 13 and the ceiling of 15 from the index.

## Check a real module

Supply a local Git repository containing [Starlette a82d635](https://github.com/Kludex/starlette/tree/a82d6354056b4a4e6454d95868677077b7fbb60d).
The driver reads only the pinned `starlette/routing.py` blob, without
fetching or importing it. It edits only a temporary copy.

```sh
python3 examples/field/python-complexity/run.py --starlette /path/to/starlette
```

Of six top-level functions, only `compile_path` exceeds the limit.
Its score of 15 is accepted after freezing. Adding one conditional in
that function raises the score to 16 and both rules must fail.

The [extractor](extractor/extract.py) starts at one and adds one per
`if` or conditional expression, `for`, `async for`, `while`, exception
handler and Boolean `and` or `or` operator. This is a local complexity
convention. It skips nested definitions and methods. It does not count
match cases or comprehension clauses as decisions. A relative path and
top-level function name identify each function. A rename creates a new
identity. The extractor rejects duplicate keys and reports modifications
by comparing syntax trees without source locations.
