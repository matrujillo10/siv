# Moving 45 checks into SIV

A team already had 45 checks in a Python and TypeScript monorepo. Why
move them? A passing build could hide quite different decisions. Was an
optional association allowed to lose its foreign key? Could a test in a
subdirectory stand in for a sibling test? Would yesterday's approved debt
also excuse a new component?

The team ran SIV alongside the existing gate. **Both agreed on 523 comparison
cases after input repairs. They disagreed on 13 of 82 additional probes.**
The second result is a reason to try the migration. It is also a reason
to keep the old gate in charge while owners decide what each rule should mean.

| The private pilot | What it cost or established |
|---|---|
| 11,549 tracked files | The pilot selected 4,669 distinct current files plus a comparison snapshot. |
| 45 checks → 210 active rules | 21 extractors supplied 186,539 entities and 261,778 relations. |
| 52,389 added lines | 34,039 were tests and fixtures. Extractors accounted for 59% of implementation lines. |
| 135.47 s for the old gate and 144.32 s for SIV | Both ran full checks with two workers. SIV used less CPU time and had a smaller median sampled peak, 1,038 MiB versus 2,797 MiB. |
| 175.72 s with the SIV cache invalidated | An unchanged run took 9.81 s. Inserting a newline in one Python file took 96.28 s. |
| 209 passing rules, one baselined | Five known findings remained. Separately, 103 exceptions covered 107 findings. |

The figures above come from one private, frozen pilot. The
[gate comparison](measurements.md#a-matched-comparison-with-the-existing-gate)
used four paired rounds with SIV's cache bypassed. SIV took longer
in all four. The separate cache study used three rounds including the
launcher and preparation of the staged inputs. The launcher could reuse
a cache across snapshots. The built-in `siv run --staged` command uses
a fresh store. Both studies report medians on a shared host.
See the [method and limitations](measurements.md),
[35 individual observations](timings.csv) and [all 45 checks](controls.md).

## Run a small version

This independent photo gallery example ports seven obligations from the
pilot's patterns. It uses new, public fixtures. Its small timings and
test outcomes are separate from the monorepo measurements.

The static example uses 211 lines for two local extractors, 91 for
the ruleset and 47 for project configuration. It reuses the SQL extractor.
The [two change rules](changes/README.md) add 86 extractor lines, 33 ruleset
lines and 18 configuration lines. Tests, drivers and example inputs add
375 and 191 lines respectively. We counted physical lines, including blanks
and comments, excluding Markdown and the existing SQL package.

Use Git, Python 3.12, Z3 and the Rust toolchain pinned by the SIV checkout.
Review the [worker extractor](workers/extract.py), the
[component classifier](ui/extract.py) and the [SQL companion](../../../stdlib/sql/README.md).
The runtime explicitly trusts that companion from the same repository.
From the SIV repository root, build both binaries in the same directory.

```bash
cargo build --locked --target-dir target -p siv-cli -p siv-extract-sql
export PATH="$PWD/target/debug:$PATH"
siv --version
git rev-parse HEAD
siv --project examples/field/migration doctor --format json
python3 examples/field/migration/run.py
```

Check that the two revisions match. SIV looks for a regular executable
named `siv-extract-sql` beside the physical CLI. Adding another directory
to PATH cannot supply the missing companion.

[The driver](run.py) uses a temporary Git index. It certifies all three
extractors and the ruleset, runs integration cases and checks the exact
finding identities. It needs no application dependencies or database.
Driver exit 0 means every expected acceptance, rejection and input error
occurred. Running `siv --project examples/field/migration run` directly on the
unmodified example instead exits 1 for the missing test.

## A configuration edit breaks unchanged code

The [export job](app/jobs/export.py) can run for 20 seconds. The
[images pool](app/pools.toml) allows 30 seconds. Change just that limit to
20. The pool still fits within its own request timeout of 40, but the job
no longer fits within its pool. A different pool's 90-second allowance
cannot satisfy the rule.

```siv
rule release.timeout on Release {
  summary "Run each job within the limit of its own worker pool"
  docs "./docs/deadlines.md"
  invariant {
    for j: Job
    assert j.timeout_s > 0 and (exists p: Pool where (p.name == j.pool and j.timeout_s < p.limit_s))
  }
}
```

Only the configuration file is re-extracted. The
[binder](siv/binder.siv) maps the worker and pool facts into the same model.
The [deadline rule](policy/rules/deadlines.siv) joins them by name. SIV
reports the unchanged job at `app/jobs/export.py:2`. This is where a single
file check would miss the interaction.

## Follow the rest of the run

| Change made by the driver | Expected result | Why |
|---|---|---|
| Start with a missing test for Tile | Exit 1 | One existing violation has no approval yet. |
| Freeze just that finding | Exit 0, one `BASELINED` | The ruleset allows a baseline on the test rule. An independent print-layout exception covers one missing story. |
| Shorten the pool deadline | Exit 1 | `release.timeout` catches the cross-file regression described above. |
| Replace a lookup in a local map with a helper that queries the store | Exit 1, also without cache | [Reachability](policy/rules/reads.siv) links the loop on line 12 to the read on line 7. |
| Stage the regression and repair only the working tree | Local exit 0, staged exit 1 | CI would receive the broken version if the staged files were committed. |
| Supply the timeout as text | Exit 3 | The extractor rejects the input before evaluation. No rules get a verdict. |
| Drop the foreign key from nullable `album_id` | Exit 1 | [The reference](policy/rules/albums.siv) is required whenever an ID is present. |
| Add Drawer without companions | Exit 1, two new findings | Neither Tile's baseline nor the print-layout exception covers Drawer. |
| Give Tile a test | Exit 1, stale entry | The old approval is now unnecessary. Pruning it restores exit 0. |

The [passing integration case](siv/integration/healthy.toml) reads a
batch before entering a loop. The [failing case](siv/integration/misrouted.toml)
checks every rule against the wrong pool, a hidden database read, an
unrelated foreign key and misleadingly similar file names. The expected
tuples ensure the right subject failed.

## Can the UI rules travel?

The [second consumer](../survey/companions.py) uses the same ruleset
and UI extractor. It activates only the two companion rules. The
gallery's exception and baseline stay behind. Run the first command
offline or use the second to stream a pinned Elastic EUI archive.

```bash
python3 examples/field/survey/companions.py
python3 examples/field/survey/companions.py --eui
```

On the local sample, Tile and PrintLayout each fail one rule. On
[EUI 106.0.0](https://github.com/elastic/eui/blob/62940d8feac0aba6421bb48dbc29290d3e675038/packages/eui/package.json#L4),
the results depend on what counts as a component. We selected regular
TSX files recursively under `packages/eui/src/components/` and compared
each reported path with a direct filename check, with and without the cache.
This separate public source example is subject to
[EUI's license](https://github.com/elastic/eui/blob/62940d8feac0aba6421bb48dbc29290d3e675038/packages/eui/LICENSE.txt)
and stays outside the 49-project survey. No EUI code is included or run.

| Selection | Files | Candidates | Missing exact test | Missing exact story |
|---|---:|---:|---:|---:|
| [Badge family](https://github.com/elastic/eui/blob/62940d8feac0aba6421bb48dbc29290d3e675038/packages/eui/src/components/badge/index.ts#L9-L18) | 12 | 4 | 0 | 0 |
| Add the `text_diff` directory | 15 | 5 | 1 | 0 |
| Rename one test in the temporary copy | 15 | 5 | 0 | 0 |
| All original paths | 1,548 | 999 | 698 | 768 |

EUI documents [sibling tests](https://github.com/elastic/eui/blob/62940d8feac0aba6421bb48dbc29290d3e675038/wiki/contributing-to-eui/testing/unit-testing.md#L21-L24).
The extra story requirement is ours. The hook in
[`text_diff.tsx`](https://github.com/elastic/eui/blob/62940d8feac0aba6421bb48dbc29290d3e675038/packages/eui/src/components/text_diff/text_diff.tsx#L50-L60)
already has a [test](https://github.com/elastic/eui/blob/62940d8feac0aba6421bb48dbc29290d3e675038/packages/eui/src/components/text_diff/text-diff.test.tsx#L12-L26).
The hyphen in `text-diff.test.tsx` differs from the underscore in the
hook filename. Renaming that test clears the finding without adding coverage.

Across the full tree, 785 paths triggered at least one rule, including
514 [generated icons](https://github.com/elastic/eui/blob/62940d8feac0aba6421bb48dbc29290d3e675038/packages/eui/src/components/icon/assets/accessibility.tsx#L9)
that triggered both. Before enabling this in CI, restrict the population
to the UI exports the project actually wants to govern. Keep running the
test suite. A matching filename alone says nothing about its assertions.

## Check a pull request

The [companion example](changes/README.md) ports two more patterns from the
same study. It compares revisions to check whether a changed public API
has an updated guide and whether inline type suppressions grew. It uses
a separate temporary Git history so the static walkthrough needs no base.

```bash
python3 examples/field/migration/changes/run.py
```

## Where the pilot paid off

- **Name the exception precisely.** The old policy allowed a missing
  value in a relationship. In a controlled edit it also accepted removal
  of the foreign key. A separate obligation preserves referential integrity
  while still allowing nulls. The owner must approve the policy change.
- **Make identity reviewable.** Eight rendering sites represented five
  properties. Counting sites inflated the debt. The pilot counted the
  five properties and retained the eight locations as evidence.
- **Test the checker with plausible mistakes.** A component and a nested
  component can share a stem. In four probes the old mapping missed two
  violations and aborted twice. Matching the exact sibling path made all
  four reject the intended change.
- **Keep a boundary around static evidence.** A reachable call can be dead
  code. A test file can be empty. The gallery checks structure. Runtime tests
  still own actual query counts, rendering and behavior.

## How to start smaller

Pick a decision that depends on two files. Identify the facts on each side
and the smallest edit that breaks the contract. Start with a check on a
temporary copy. Compare its findings with a maintainer's expectations on
real changes. Only then settle exemptions and enforcement. Where an existing
tool already gives the needed answer cheaply, keep that tool.

Try the [open-source survey](../survey/README.md) for public snapshots, or
[discover a rule](../../../skills/discover-rules/SKILL.md) in your own project.
