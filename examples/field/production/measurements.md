# Time, memory and size of a production SIV setup

The [case study](README.md) follows a private Python and TypeScript
monorepo with 210 active rules. A typical review starts with three
questions. How much code supplies evidence? Which inputs get read
again after a small edit? Which findings still need a human decision?

| Question | Observation | Where to inspect it |
|---|---|---|
| How much code? | 11,549 files in the snapshot. The team selected 4,669 current files. | [Repository and adoption cost](#repository-and-adoption-cost) |
| How much work repeats? | A Python edit reused 184 of 210 rules but took 96.28 s at the median. | [Repeated trials](#repeated-trials-on-the-frozen-tree) and [21 extractors](#extractor-costs) |
| What could reviewers act on? | Five existing findings in a baseline, 107 covered by exceptions and no new blockers on the measured tree. | [Rule inventory](controls.md#the-14-rule-packages) |

These are aggregate measurements of one frozen setup. The existing
checks retained merge authority. The private tree, exact policies and
fixture inputs are unavailable here. The [public gallery](README.md#run-the-production-patterns-locally)
uses a separate workload and new code. For independent measurements
with downloadable inputs, see the [open source trials](../survey/results.md).

## Repository and adoption cost

| Population | Files | Bytes | Physical lines in text files |
|---|---:|---:|---:|
| Tracked snapshot including SIV setup | 11,549 | 180,286,062 | 2,770,821 |
| Python | 4,554 | 44,531,227 | 1,054,678 |
| TypeScript | 1,357 | 13,093,674 | 347,987 |
| TSX | 3,494 | 17,873,670 | 449,645 |
| Current inputs selected at least once | 4,669 | 52,526,653 | 1,336,623 |
| Comparison inputs selected at least once | 4,187 | 41,421,523 | 1,000,157 |

The rows overlap. The three source extensions alone account for
1,852,310 lines. The current selection includes 1,651 Python files,
667 TypeScript files and 2,212 TSX files. Files that supply configuration,
schemas, guides and other inputs make up the rest.

We counted tracked regular files with Git's tree inventory and read blob
bytes. Lines count LF characters plus a nonempty last line without an LF.
We counted blank lines, comments, tests and generated files. We omitted
80 files containing NUL bytes from the line count alone. We applied each
extractor's targets and patterns and checked the counts against the profile.
Within each revision a path counts once. The extractor table below also
counts repeated reads by different extractors and a generated rename map.
The launcher prepared its own comparison inputs.

| Area | Changed files | Implementation lines | Test and fixture lines | Guide lines | All added lines |
|---|---:|---:|---:|---:|---:|
| Extractor packages and shared code | 476 | 9,961 | 26,962 | 465 | 37,388 |
| Rule packages, including models | 636 | 3,899 | 4,561 | 644 | 9,104 |
| Project configuration, bindings and approvals | 9 | 982 | 0 | 0 | 982 |
| Installation, comparison tooling, hooks and CI | 34 | 2,037 | 2,516 | 362 | 4,915 |
| **Total** | **1,155** | **16,879** | **34,039** | **1,471** | **52,389** |

**Most of the code was in the extractors.** They accounted for 59%
of the implementation lines and 79% of the tests and fixtures. A team
considering a first rule should check for a suitable extractor first.
For example, the [gallery](README.md) needs a project-specific Python
reader for worker declarations but reuses the SQL package unchanged.

We checked the review inventory against Git's line counts for all 1,155
changed files. Each file counted in one area and one of three columns.
The 314 implementation files include configuration, package manifests,
494 lines of a vendored SDK and a 72-line lockfile. The 729 test and
fixture files include expected facts. There were 112 guide files.
These are lines to maintain or review, including generated material.

One line was removed. Reviewers grouped the work into 15 parts. Excluding
tests and fixtures left 18,351 changed lines. This is the full parallel
setup, including the tools for comparing decisions. It does not predict the cost
of adding one more rule. The study did not measure staff hours, financial
return or ongoing maintenance.

## Where the time went

The original handoff recorded this sequence on the same staged tree with
two workers. Each row is one observation.

| Condition | Launcher wall time | Inside SIV | Scopes extracted | Rebuilt projection |
|---|---:|---:|---:|---|
| Invalidate the SIV cache | 145.20 s | 142.29 s | 2,520 | Yes |
| Repeat with no change | 6.12 s | 2.57 s | 0 | No |
| Bypass cache reads and writes | 138.48 s | 135.61 s | 2,520 | Yes |

The launcher includes preparing the snapshots and starting SIV. All three
reports agreed after removing profile and cache metadata. The first run
spent **114.18 s extracting**, 8.11 s binding, 9.93 s evaluating, 0.96 s
hashing and 0.34 s discovering files. The bounded logical check took
15.63 s, of which 7.04 s overlapped other work. Adding stage times
would count some work twice.

### Repeated trials on the frozen tree

Three rounds used the same staged tree, base and two workers. The table
gives launcher wall time in seconds. Memory columns show the largest
sampled peak across rounds two and three. The process tree includes
the launcher, SIV and its descendants. The SIV column isolates the engine.

| Condition | Median | Range | Scopes extracted | Rule cache hits / 210 | Tree MiB | SIV MiB |
|---|---:|---:|---:|---:|---:|---:|
| Invalidate cache | 175.72 | 167.12–216.62 | 2,520 | 0 | 1,105 | 482 |
| No change | 9.81 | 6.18–9.91 | 0 | 210 | 184 | 42 |
| One Python file | 96.28 | 88.53–111.57 | 7 | 184 | 899 | 471 |
| One TSX file | 71.69 | 66.64–87.79 | 6 | 198 | 831 | 460 |
| Both files | 159.22 | 142.08–165.43 | 11 | 182 | 1,074 | 479 |
| Tighten one rule | 31.64 | 28.07–31.89 | 0 | 209 | 485 | 450 |

[All 35 observations](timings.csv) include 18 main measurements, 12
restorations and five cache-bypassed controls. All 30 runs agreed with
their corresponding controls. To compare the JSON reports we excluded the
profile, projection-reuse flag and cache-hit flags. We retained findings,
locations, rule identities, counts, exceptions, debt and exit codes.
The initial tree also matched the handoff report.

The measurement host was a shared x86-64 Linux worker with an Intel
Xeon Platinum 8573C, a four-CPU quota, 16 GiB memory limit and a
temporary in-memory checkout. It ran a release build of
[SIV 9f08fe6](https://github.com/matrujillo10/siv/tree/9f08fe6f8d7d2203fc86689c2b8efa4829cefb10),
Z3 4.15.4 at scope three, Python 3.14.10 and Node 24.22.3.
The project launcher read the Git index and a fixed comparison revision.
It materialized their inputs in a temporary directory, then invoked
`siv run`. Outside CI, it could reuse the local SIV cache across these
temporary directories. The built-in [`siv run --staged`](../../../docs/reference/cli.md#comparing-source-snapshots)
uses a fresh store and rejects `--invalidate-cache`. A hook using that
command should not expect the cached repeat shown here.

We timed the launcher with a monotonic clock, redirected
the complete JSON profile to a file and varied edit order by round.
Only the SIV cache was invalidated. We did not flush OS or language caches.

On the three unchanged runs, 3.60, 6.04 and 6.87 seconds fell outside
the engine's reported time. That accounts for 58–70% of wall time. This
difference includes preparation, startup, reporting and cleanup. It does
not isolate the cost of reading the index.

Other builds and analyses shared this machine. The CSV includes
approximate concurrent CPU seconds from the container. We sampled
resident memory through Linux process statistics approximately every
100 ms. A tree sum can count shared pages twice and miss short peaks.
The first round lacked complete process-tree sampling and has blank memory
cells. These are small-sample observations, unsuitable as CI time limits.

The Python and TSX edits each inserted one leading newline into an
application file. The two-file edit combined them. Source locations
therefore changed, even though behavior did not. For the policy edit we
removed a previously allowed name from a file placement rule. That caused
exactly one rule to fail without re-extracting any files. Every changed
tree was restored and checked before the next edit.

A scope is one unit of extractor work. In a per-file extractor, changing
one file can mean reading just that file again. In a per-target
extractor, the same edit can invalidate a graph of thousands of files.
The two edits shared two extractors. Adding the individual costs would
overstate the combined work.

On the Python edit, seven scopes needed fresh work. One of them held
a 1,248-file graph. The median for the entire extraction stage was
80.75 s. The median for evaluating rules was 1.52 s, with 184 results
reused. For the rule edit, extraction took about 0.05 s, while checking
logical consistency took 13.30 s and binding took 11.00 s at the median.
We report these medians independently. They come from different runs
and cannot be added to reconstruct a wall time.

The CSV records seconds for launcher and CPU times, milliseconds for
engine stages and KiB for sampled peaks. An empty overlap field means
the profile emitted no overlap value. The rule edit and its uncached
control returned exit 1 as expected. All other commands returned 0.

### Extractor costs

Here are the 21 producers in the original invalidated run. The names
describe their functions. Times are elapsed intervals per extractor and
can overlap. The same file can appear in several rows. The 33,514 input
matches are therefore much larger than the count of unique paths.

| Input or analysis | File matches | Scopes | Entities | Relations | Seconds |
|---|---:|---:|---:|---:|---:|
| Python syntax and references | 1,248 | 1 | 108,774 | 174,599 | 41.49 |
| TSX syntax and references | 2,880 | 1 | 33,017 | 50,138 | 19.33 |
| Python quality markers | 2,496 | 2,496 | 2,496 | 0 | 12.64 |
| Component property metadata | 2,885 | 1 | 207 | 0 | 9.85 |
| Python call targets | 547 | 1 | 14 | 3,523 | 8.78 |
| Type information | 2,883 | 1 | 738 | 463 | 7.10 |
| Duplicate UI fragments | 2,880 | 1 | 8 | 0 | 4.79 |
| Module structure | 548 | 1 | 3,049 | 5,677 | 4.61 |
| Component similarity | 3,752 | 1 | 1,959 | 0 | 2.83 |
| Deployment configuration | 3 | 3 | 4 | 0 | 2.08 |
| Migration history | 328 | 1 | 3,163 | 1,815 | 1.58 |
| Database schema | 1 | 1 | 10,087 | 19,567 | 1.45 |
| Guide changes | 7,788 | 1 | 24 | 0 | 1.38 |
| Client metadata | 3 | 3 | 18,573 | 580 | 1.11 |
| API description | 1 | 1 | 1,137 | 2,196 | 0.45 |
| Component catalog | 1 | 1 | 435 | 0 | 0.44 |
| Guide coverage | 3,486 | 1 | 232 | 205 | 0.36 |
| Test placement | 688 | 1 | 1,815 | 2,579 | 0.28 |
| Module registry | 1 | 1 | 805 | 436 | 0.22 |
| Changed-code complexity | 1,094 | 1 | 0 | 0 | 0.19 |
| Python project settings | 1 | 1 | 2 | 0 | 0.17 |
| **Total** | **33,514** | **2,520** | **186,539** | **261,778** | |

The Python graph dominated one full pass. Its 1,248 inputs formed a single
scope. In contrast, the per-file Python checks had 2,496 independent scopes.
The change-complexity extractor saw no eligible changes in this comparison.
It still read 1,094 inputs. Six unbound kinds accounted for 15,231 raw
relation facts. The table counts every fact the producers emitted. The
bindings determine which facts enter the policy model.

The most expensive individual rule checked data loading inside UI rows.
It took 3.10 s for 2,042 subjects. The next took 1.62 s for 290 tuples.
A subject count alone cannot explain query cost. These are parts of the
evaluation time above. For this workload, narrowing expensive extraction
targets safely would be the first performance experiment.

## Backend rule populations

The following rows are specific checks from the [18 backend controls](controls.md#application-architecture-and-operations).
We compared each rule's reported population and verdict across the three
cache-invalidated trials. The counts and verdicts agreed. They describe
one tree measured three times. The public examples use separate inputs.

| Check | Population in each run | Findings covered by exceptions |
|---|---:|---:|
| Parse the files used to check for repeated reads | 547 Python files | 0 |
| Inspect possible repeated reads or network operations | 3,852 call sites | 0 |
| Check task deadlines against the central budget | 3 pairs | 0 |
| Compare leases with their tasks | 2 pairs | 0 |
| Require references on ownership columns | 218 columns | 0 |
| Check ownership on both ends of a reference | 406 foreign keys | 23 |
| Require readable revision metadata | 325 migrations | 0 |
| Resolve migration parents | 333 parent references | 0 |
| Check that the selected head is unique | 1 head | 0 |

All nine reported PASS after policy permissions. For example, a reviewer
should still examine why 23 findings on ownership across references
were allowed. The rows measure different populations and can overlap.
A call site is a static subject. The count cannot tell you how many
queries executed or how often a code path ran.

## What the green run actually meant

The [45 original checks](controls.md) consisted of 36 strict checks, eight
budgets that could only shrink and one lower bound. The team split them into
210 active rules. One original check needed 23 separately tested obligations.

| Observation | Meaning |
|---|---|
| 209 rules passed | 21 had no applicable entities or tuples. A prohibition can legitimately have none. Review this count before trusting a green run. |
| One rule was baselined | Five existing UI properties had eight use sites. The property owned the debt. Removing one use did not clear a property still used elsewhere. |
| 103 active exceptions matched 107 findings | 99 matched once and four twice. All had a use. An exception is a policy permission, separate from recorded debt. |
| No new blocking violations | The same run had no technical errors, skipped rules, stale entries or missing-evidence results. |

SIV reported 180 entity populations, 12 tuple populations, eight global
rules, eight witness populations and two witness-tuple populations. The 21
empty populations were 19 entity and two tuple checks. There is no useful
single total obtained by adding those different kinds of coverage.

## Where the old and new gates differed

### The original acceptance tests

Each comparison case was a small project with a known decision.
Initially 87 failed to bind because a reference had no endpoint. Two more
had invalid syntax. These were technical errors before rule evaluation.

- One endpoint was a producer mistake. A standalone story was legal, but
  the producer emitted an edge to a nonexistent component. Correcting the
  producer made the original input usable.
- The team retained the other 88 originals as error controls and applied
  repairs in separate copies. The repairs supplied 106 missing files and
  changed eight others. Rechecking the old gate on each pair guarded
  against silently changing the decision to make SIV pass.

| Compared cases | Accepted by both | Rejected by both | Total |
|---|---:|---:|---:|
| Original inputs, including the producer fix | 155 | 280 | 435 |
| Repaired copies | 45 | 43 | 88 |
| **Total** | **200** | **323** | **523** |

Of 281 rejections with comparable line locations, 270 agreed exactly, six
pointed elsewhere and five grouped multiple reasons differently. Of 42
without comparable lines, six produced a different number of messages.
The raw diagnostic comparison still exited 1. **Matching decisions left
17 differences for reviewers.** When choosing an enforcement gate, check
whether the proposed fix still points at the right declaration.

### New cases designed to find disagreements

| Probe | Cases | Same blocking decision | Different |
|---|---:|---:|---:|
| Deployment configuration | 24 | 14 | 10 |
| Duration boundaries | 42 | 39 | 3 |
| Registry consistency | 11 | 11 | 0 |
| Catalog inputs | 5 | 5 | 0 |
| **Total** | **82** | **69** | **13** |

Six valid settings changed from reject to accept when formatting or
comments disturbed the old reader. Four changed in the other direction
because a value appeared only in a comment or another block. Three numeric
values lay outside the finite, safely representable domain of the new
check. One missing catalog blocked in both gates, once as a technical
error and once as a rule violation. That last case belongs to the 69.
These are targeted probes. Their disagreement rate says nothing about
the frequency of defects in an arbitrary codebase.

Two separate follow-ups illustrate why independent controls matter.
A nullable association could lose its required foreign key under the
previous check. The [SQL example](policy/docs/albums.md) separates those
two properties. The initial port also confused neighboring component
paths. Four inputs exposed two missed violations and two aborts. Matching
the exact sibling path made all four report the intended violation.

### How far the tests went

- 21 extractor packages used 62 fixture inputs and 21 incremental
  determinism checks. Regeneration matched 5,296 facts, including
  multiplicity and source locations. Of 62 files, 52 were byte-identical.
  Ten differed in order, serialization or optional headers.
- 14 rule packages used 420 scenarios. All 248 declarative rules
  certified. The project activated 210 of them. The 523 cases actually
  triggered 187 different active rules.
- Additional source mutations triggered 22 more. The remaining rule
  compared two producers reading the same registry. A controlled disagreement
  between producer outputs triggered it. That is weaker evidence than a
  source edit. These follow-ups stay outside the 523.

## A workflow is more than a rule suite

An earlier revision of the setup replayed three merged changes against
their first parents and one controlled change to a comparison revision.
The two gates agreed on all 135 decisions for real changes and all 45 for
the controlled comparison. The control kept the candidate identical but
changed which functions counted as new. Both gates rejected an average
complexity of eight against a limit of five. In a separate push simulation,
the old runner dropped the base and missed the comparison. Preserve the
base and verify the exact staged tree in a hook.

### A matched comparison with the existing gate

Which gate finished sooner on this particular input? We ran the full
existing gate and the staged SIV launcher on the same unchanged tree
and base, four times each. Each used two workers. We alternated which
one went first. We bypassed SIV's cache on every run to measure full
work. The old runner used its normal full scope. We did not flush
filesystem caches or build a fresh machine for each command.

| Round | First | Old wall s | SIV wall s | Old CPU s | SIV CPU s | Old tree MiB | SIV tree MiB |
|---|---|---:|---:|---:|---:|---:|---:|
| 1 | Old | 129.72 | 151.75 | 201.01 | 186.72 | 2,793 | 1,048 |
| 2 | SIV | 140.20 | 143.47 | 216.06 | 180.07 | 2,772 | 1,007 |
| 3 | Old | 140.38 | 145.17 | 218.50 | 179.99 | 2,818 | 1,044 |
| 4 | SIV | 130.75 | 139.81 | 204.06 | 175.01 | 2,801 | 1,031 |

With full checks, the existing gate took **135.47 s** at the median and
SIV took **144.32 s**. Median CPU use was 210.06 and 180.03 CPU seconds,
respectively. The median of the sampled peaks was 2,797 MiB for
the old gate and 1,038 MiB for the SIV process tree. Workers can
consume CPU at the same time, so CPU seconds and elapsed seconds can
favor different implementations.

Each run returned exit 0. The old gate completed all 45 checks.
SIV reported 209 passing rules and one baselined rule.
We checked the findings of each implementation against its own
recorded report. The gates have different representations of findings
and different policies in some edge cases. These runs cannot establish
parity on arbitrary changes.

Wall time includes the launcher and producing a report. The old runner
used a wrapper that also serialized the computed findings. SIV included
the JSON profile, logical check and preparation of the staged snapshot.
CPU seconds sum work across processes. Process-tree RSS uses the sampling
method described above. Other processes used approximately
3.9–18.0 CPU seconds per trial. The earlier 175.72 s series invalidated
and repopulated SIV's cache under a different concurrent load. Its
timings cannot isolate the cost of cache writes by subtraction.

The comparison describes these complete workflows. It cannot predict
latency for a smaller pre-commit selection or for other repositories.

### Earlier replay on different revisions

A separate comparison on the four historical pairs used one worker,
the full old gate and SIV with its cache disabled. Median wall times
were 321.2 s and 328.1 s respectively, one measurement per pair under
shared load. This was an earlier version of the integration. It gives
no grounds to promise faster full checks than the original tool.

In addition to 2,380 tests of the existing system, the team recorded
75 Python tests, 12 JavaScript tests and eight integration comparisons.
A local replay of the CI job took about 13 minutes. The verification step
took 182.3 s. Certification and comparison took another 560.3 s. Hosted CI
skipped the expensive job, so the local numbers are not hosted-runner timings.
Editor trials ranged from about 47 to 56 s, with one over 60 s under load.
The study does not support running the full suite on every keystroke.

## Measure your own project

Start with a disposable checkout with a configured and reviewed project.
Use the same base and candidate for each run. If there are temporal rules,
pass the same explicit comparison revision each time. Measure the launcher
separately if it prepares inputs or calls other checks.

```bash
out="$(mktemp -d)"
time siv run --profile --invalidate-cache --format json > "$out/first.json"
time siv run --profile --format json > "$out/repeat.json"
time siv run --profile --no-cache --format json > "$out/fresh.json"
```

Keep the output outside the extraction targets. Record the exit code, build
revision, scope and expected subjects. Change one file in a disposable
copy, compare with a fresh check, restore it, and try a change to the rule.
Compare finding identities, lines, exceptions and debt as well as the
top-level verdict. Investigate discrepancies before quoting a speedup.

[Run the gallery](README.md) · [Review all 45 checks](controls.md) · [Try the public repositories](../survey/README.md)
