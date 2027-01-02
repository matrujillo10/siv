# A 210-rule SIV setup for a production monorepo

Can a deployment change break a worker whose code never changed?
The worker has a deadline in Python. The service sets a request timeout
in deployment configuration. A queue owns the lease. Three teams could
review three reasonable numbers and still miss that a job may outlive
its request.

This case study follows the verification setup for one private production
codebase with **11,549 tracked files** and **1.85 million lines of Python,
TypeScript and TSX**. The team ran SIV alongside its existing checks.
Those checks retained merge authority. The team tested the full CI job
locally. Hosted CI skipped it. This is a snapshot of that setup. The
[runnable gallery](#run-the-production-patterns-locally) uses original
public code and independent data.

**The trade-off.** SIV made the agreement between
several inputs explicit. In [four paired full checks](measurements.md#a-matched-comparison-with-the-existing-gate)
it took longer every time, with a median of 144.32 s versus 135.47 s.
The median sampled peak fell from 2,797 to 1,038 MiB.
[Thirteen of 82 targeted probes](measurements.md#new-cases-designed-to-find-disagreements)
produced different decisions that needed review. If one cheap lint
check already answers the question reliably, keep it.

[Run a change through Git and CI](#run-the-production-patterns-locally) ·
[Explore the 45 controls](controls.md) ·
[Inspect time, memory and size](measurements.md) ·
[Download 35 observations](timings.csv)

## Four backend checks to try

The team used 72 rules for architecture and operations and 70 for data
and migrations. These 142 rules covered 18 of the [45 controls](controls.md).
The counts below come from the [same production snapshot](measurements.md#backend-rule-populations).
The public examples demonstrate selected parts with new code and data.

| Review question | What the team checked | Reproduce a failure |
|---|---|---|
| Can a helper introduce repeated reads? | One rule checked 547 Python files for syntax errors. Another examined 3,852 call sites for repeated queries and network calls. | [Replace a local lookup with a query](policy/docs/reads.md). The loop on line 12 reaches a read on line 7. |
| Does a configuration edit break an unchanged job? | Seven rules compared settings from code and deployment files, including three job and limit pairs. | [Lower the matching pool limit](#a-configuration-edit-breaks-unchanged-code) to exactly the job deadline. |
| Can an optional ID point to a missing row? | One ownership rule examined 218 columns. A separate check looked at both ends of 406 foreign keys. | [Drop the album reference](policy/docs/albums.md) while leaving the column nullable. |
| Do two valid branches leave one migration head? | Eight rules covered history and configuration. The snapshot had 325 migrations, 333 parent references and one head. | [Combine the two branches](migrations/README.md). SIV identifies both heads. |

The [gallery driver](run.py) reproduces the first three edits.
The [migration driver](migrations/run.py) tests the fourth in its own
project, separate from the nine-rule Git workflow.

## How the team assembled the model

| Step | Production snapshot | Decision for a new project |
|---|---|---|
| Select inputs | 24 targets covered 4,669 distinct current files and 4,187 comparison files. | Choose a review boundary. A config file can affect code outside the diff. |
| Extract facts | 21 extractors produced 186,539 entities and 261,778 relations before projection. | Reuse parsers across rules. Read a target together only when facts depend on neighbors. |
| Connect facts | Three binder files held 89 entity bindings and 53 relation bindings. | Map facts to policy concepts once. Keep an entity's membership independent of the edges it participates in. |
| Choose policy | 14 packages certified 248 declarative rules. The project activated 210 to enforce 45 controls. | Choose the obligations applicable to this product. Keep package tests separate from project selection. |
| Review the result | 209 rules passed. One reported five known findings. No new finding blocked the SIV run. | Review empty populations, permissions and recorded debt before accepting the result. |

The full inventory breaks down [each producer's inputs and cost](measurements.md#extractor-costs)
and [each package's active rules](controls.md#the-14-rule-packages).
The same source can feed several extractors. The 33,514 file matches
include repeated reads, both revisions and a generated rename map.

### Follow a deadline from input to decision

The production deadline package had **seven rules**. The counts below
come from the frozen run. Each row answers a different review question.

| What SIV checked | Evidence in that run |
|---|---|
| Is there a central deadline and a deployed service to compare? | Two existence rules each found one witness. |
| Can SIV compare the values? | One rule checked the timeout on one service. Another checked six duration declarations. |
| Does the central deadline fit inside the request timeout? | One pair of values. |
| Do individual tasks fit inside the central budget? | Three task and budget pairs. |
| Will each lease last longer than the work it covers? | Two task and lease pairs. |

The first two questions matter. Checking every available pair can
succeed when there are no pairs. The presence rules give a missing
service its own failure. In [controlled configuration edits](measurements.md#new-cases-designed-to-find-disagreements),
a value written only in a comment or in a different block had previously
been enough to pass four cases. Reading the live setting caught all four.
These were test inputs. The study did not measure incidents prevented.

## What ran at each review step

| When | Which inputs | How the team used the result |
|---|---|---|
| Editor, on demand | Working files, including new nonignored files. Six UI controls used 13 rules. | Show feedback for a component and its companions without staging edits. Trials took 47–56 s, once over a minute under load. |
| Before commit, opt-in | The Git index after formatting and a unique merge base with the target branch. | Report findings on the proposed commit. A missing or ambiguous base meant this check could give no assurance. |
| Pull request | The proposed merge tree against the target commit. | Inspect the report on a fresh checkout. Changes to verification code also triggered package certification and fixture checks. |
| Push to the main branch | The new commit against the previous tip. | Preserve the prior state for checks such as keeping complexity from increasing. |

The project pinned its toolchain, prepared both snapshots in a custom
launcher and kept the comparison revision with the report. A local
replay of the CI job took about 13 minutes, including certification and
comparison. Hosted CI skipped that expensive job. A skipped job provides
no passing evidence. The public example below uses the stock CLI and
deliberately makes its local hook blocking so you can see a rejection.

### What a passing review still had to explain

- **Coverage.** Twenty-one rules saw zero applicable entities or tuples.
  An empty set makes sense for a prohibition. A missing required service
  needs its own existence rule.
- **Permission.** 103 exceptions covered 107 findings. Four exceptions
  each matched twice. Check whether the second match was intended.
- **Debt.** Eight rendering sites used five existing UI properties. The
  baseline tracked the five properties and kept the eight locations as
  evidence. One new property still needs review.

### What another change cost

| Staged workload | Median wall time | Rules reused out of 210 |
|---|---:|---:|
| No change | 9.81 s | 210 |
| Tighten one rule | 31.64 s | 209 |
| One TSX file | 71.69 s | 198 |
| One Python file | 96.28 s | 184 |
| Both files | 159.22 s | 182 |
| Invalidate cache | 175.72 s | 0 |

Each median covers three runs on a shared host with two workers, including
snapshot preparation. The file edits each added one newline. The project
launcher retained a local cache across snapshots. **Stock `siv run --staged`
uses a fresh store.** The Python edit still rebuilt a graph of 1,248 files.
Check extraction scope before spending time tuning a fast rule.

The setup and comparison tools added 52,389 lines. Tests and fixtures
accounted for 34,039 lines. Extractor packages accounted for 59% of
the implementation lines. See the [size accounting](measurements.md#repository-and-adoption-cost),
[peak memory and cache controls](measurements.md#repeated-trials-on-the-frozen-tree)
and [paired comparison with the existing gate](measurements.md#a-matched-comparison-with-the-existing-gate).
These line counts include generated material. Staff hours were not measured.

## Run the production patterns locally

The public photo gallery puts **four extractors, two rule packages and
nine active rules** in one Git repository. It has a named exception for
a print layout and a baseline for one missing component test. It exercises
the decisions above at a smaller scale. Its timings cannot reproduce the
private workload.

Use Git, Python 3.12, Z3 and the pinned Rust toolchain. Review the
[worker](workers/extract.py), [component](ui/extract.py), [change](changes/extractor/extract.py)
and [SQL](../../../stdlib/sql/README.md) extractors. They run local code.
From the root of the SIV checkout, build both binaries together.

```bash
cargo build --locked --target-dir target -p siv-cli -p siv-extract-sql
export PATH="$PWD/target/debug:$PATH"
siv --version
git rev-parse HEAD
python3 examples/field/production/workflow/run.py
```

Check that the revisions match. SIV looks for the SQL executable beside
the physical CLI. The [driver](workflow/run.py) creates a temporary project,
checks the nine rules together, and runs a real [Git hook](workflow/hooks/pre-commit).
It needs no database, application dependencies, remote or GitHub account.
It changes no hooks in your checkout.

1. Shorten the pool limit and add an API parameter. Stage both edits.
2. Restore the pool budget and update the affected guide in the working
   tree. The working tree passes. The index still fails.
3. Try to commit. The hook blocks the change. A clean checkout of that
   exact rejected tree also reports both findings, even if a contributor
   bypasses the hook.
4. Stage the repairs and commit. Both the hook and a clean checkout of the
   accepted commit pass. Both still report the known debt and permission.

```text
Index without repairs      exit 1 · 2 blocking rules · 1 baselined · 1 exception used
  release.timeout at app/jobs/export.py:2
  changes.guide at features/prints/api.py:1
```

For a project you can inspect and edit, ask the driver to create a new
directory. This leaves a local Git history with a simulated target ref.
No hook is enabled automatically.

```bash
scratch="$(mktemp -d)"
python3 examples/field/production/workflow/run.py --create "$scratch/gallery"
(
  cd "$scratch/gallery"
  siv check --strict
  siv run --profile
  siv run --staged
  siv run --no-cache --against origin/main --format json
)
```

Follow the [package paths](workflow/config/deps.toml),
[targets and comparison base](workflow/config/runtime.toml),
[binder imports](workflow/config/binder.siv) and
[rule selection](workflow/config/ruleset.siv) in order. The driver copies
the two existing binders and the [exception](siv/exceptions.siv) into
the assembled project. Review the generated `siv/baselines/release.test.json`.
Run `git -c core.hooksPath=hooks commit` in that example to try the hook
on a staged edit. In a real CI checkout, fetch the candidate and target
history. For temporal checks `--against` uses their unique merge base.
Once the API edit is committed, comparing a clean checkout with `HEAD`
compares the commit with itself. The missing guide becomes visible again
when you use the target branch as the comparison base.

## Test the individual packages

The static example uses 211 lines for two local extractors, 98 for
the ruleset and 47 for project configuration. It reuses the SQL extractor.
The [two change rules](changes/README.md) add 86 extractor lines, 33 ruleset
lines and 18 configuration lines. Tests, drivers and example inputs add
375 and 191 lines respectively. These counts cover the static and change examples,
excluding Markdown, the existing SQL package and the combined workflow.
The standalone [migration example](migrations/README.md) has 76 extractor
lines, 33 ruleset lines and 15 configuration lines before inputs and tests.

```bash
siv --project examples/field/production doctor --format json
python3 examples/field/production/run.py
```

The [static driver](run.py) certifies three extractors and the release
package, tests integration cases and checks exact finding identities.
It exits 0 when every expected outcome occurred. Running
`siv --project examples/field/production run` directly on the unchanged
static example exits 1 for the missing test.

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
    assert j.timeout_s > 0
      and (exists p: Pool where (
        p.name == j.pool
        and j.timeout_s < p.limit_s
      ))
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

The [companion example](changes/README.md) demonstrates two patterns from the
same study. It compares revisions to check whether a changed public API
has an updated guide and whether inline type suppressions grew. It uses
a separate temporary Git history so the static walkthrough needs no base.

```bash
python3 examples/field/production/changes/run.py
```

## What to review with the policy owner

- **Name the exception precisely.** The old policy allowed a missing
  value in a relationship. In a controlled edit it also accepted removal
  of the foreign key. A separate obligation preserves referential integrity
  while still allowing nulls. The owner must approve the policy change.
- **Make identity reviewable.** Eight rendering sites represented five
  properties. Counting sites inflated the debt. The team counted the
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
