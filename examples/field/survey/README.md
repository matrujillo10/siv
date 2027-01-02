# Five checks on 49 open source repositories

We marked `@tanstack/query-devtools` private in a temporary copy of TanStack
Query. SIV pointed to **six unchanged manifests** that still listed it as a
required dependency. Reading only the edited file would miss all six.

Try one check on a small local example, then replay the same check against
a real source tree. These are independent experiments on pinned commits.
We make no claim of upstream endorsement or adoption.

## Choose a starting point

| If you have seen this problem | Start with | Repositories | What SIV checked | Original findings | Added by edits |
|---|---|---:|---:|---:|---:|
| A passing suite lost a test | [Python duplicate test names](python/README.md) | 10 | 140,020 definitions | 4 | 10 |
| A test compiles but the runner skips its file | [Go test filenames](go/README.md) | 8 | 35,815 entry points | 0 | 8 |
| A new crate omitted its lint settings | [Rust workspace lints](rust/README.md) | 9 | 793 members | 29 | 9 |
| An internal release dependency cannot be resolved uniquely | [JS and TS workspace links](typescript/README.md) | 14 | 2,263 declarations | 0 | 20 |
| A test dependency closes a build cycle | [Java and Maven dependency cycles](java/README.md) | 8 | 3,999 local dependencies | 0 | 24 |
| The same cycle policy across a different build system | [Cargo path dependencies](rust-cycles/README.md) | 2 | 358 local dependencies | 0 | 6 |

[The results](results.md) include the revision, repository size, selected
files, findings and cost. The [measurement table](measurements.csv) also
gives the input digest and the five median timings. See the
[individual observations](trial-times.csv). Cargo and Ruff each ran two
different checks. That gives **51 trials on 49 distinct repositories**.
SIV reported the expected subjects on all 51 one-file edits.
One edit can have more than one consequence. The 77 added findings come
from experiments. **They are not upstream defects.**

For violations in unmodified code, [compare 11 upstream fixes](history.md).
Follow [an N+1 query through a Django serializer](django/README.md), check
[which pods a disruption budget selects](etcd/README.md), or trace
[a Celery task missing at startup](celery/README.md). Each case links
the exact commits and records selected files, timings and violations.

## Try the smallest case

Use the [source CLI](../README.md#select-the-source-cli), Python 3.12 and Z3.
Review the example extractors before running them. Run from the SIV root.

```bash
python3 examples/field/survey/run.py python
```

In the [cart tests](python/fixture/test_cart.py), rename
`TestCart.test_total` to `test_empty`. Both of the remaining tests
pass, but the original empty-cart test has vanished from discovery.
The driver makes that change in a temporary copy. SIV points at
`source/test_cart.py:8`. Renaming a test in a different class to
the same name is fine.

Here is the [rule](python/policy/rules/unique_names.siv). The
[extractor](python/extractor/extract.py) records declarations and edges
between repeated definitions. The rule chooses which names matter.

```siv
rule tests.unique_names on Suite {
  summary "Give each test in a module or class a distinct name"
  docs "./docs/unique_names.md"

  invariant {
    for f: Function
    when starts_with(f.name, "test_")
    forbid exists prior: Function where f.redefines(prior)
  }
}
```

To see the actual CLI before making a policy decision, copy the package
and sample into an empty directory. This block leaves that directory
available for inspection.

```bash
work="$(mktemp -d)"
cp -R examples/field/survey/python/{siv,extractor,policy} "$work/"
cp -R examples/field/survey/python/fixture "$work/source"
siv --project "$work" check --strict
siv --project "$work" run --profile
```

Expect one matched file, three applicable definitions and zero findings.

## Would the commit still pass?

Continue in the same shell. Give the second test the name of the first.
Stage the file, then repair it without staging the repair. All changes
stay in the temporary project.

```bash
git init --quiet --template= "$work"
sample=examples/field/survey/python/fixture/test_cart.py
sed 's/def test_total(/def test_empty(/' "$sample" > "$work/source/test_cart.py"
(cd "$work/source" && python3 -I -B -m unittest discover)
git -C "$work" add siv extractor policy source
cp "$sample" "$work/source/test_cart.py"
siv --project "$work" run
siv --project "$work" run --staged
```

The two discovered tests passed. The ordinary run saw the repair and
passed too. **Expect exit 1 from the last command.** The staged project
still defines `TestCart.test_empty` twice. SIV reports the second definition
at `source/test_cart.py:8`. Stage the fix with
`git -C "$work" add source/test_cart.py` and repeat the last command to get exit 0.

For your own project, point the [target](python/siv/runtime.toml) at a
test directory and review the [file patterns](python/extractor/siv.extractor.toml).
Compare the observed definitions with test discovery in your usual runner.
A definition may never run, and a test generated at runtime may have no
declaration. Once the scope is right, use `siv run --staged` from the
project root in a Git hook and `siv run` in a clean CI checkout.

## Replay the evidence

With Go 1.20+ also available, run all six local examples offline.
The Maven example reads XML and the JS and TS example reads manifests.
Neither builds an application.

```bash
python3 examples/field/survey/run.py
```

To opt into network access, name one project from the table of results.
Try a package change or close a cycle in a project with hundreds of modules.

```bash
python3 examples/field/survey/run.py --repo TanStack/query
python3 examples/field/survey/run.py --repo apache/druid
```

Use `--archive PATH` alongside `--repo` for a local copy of the
corresponding GitHub tar.gz. To stream all snapshots, allow time and
bandwidth for several large projects. Add a language before `--all`
to limit the run.

```bash
python3 examples/field/survey/run.py --all --json > survey.jsonl
```

The [driver](run.py) keeps only the selected inputs in temporary
directories. It runs SIV and the reviewed local extractors. It never
installs, builds or executes code from the downloaded trees.
Each successful line represents a strict model check, two package
certifications, applicable integration tests and five verified executions.
A driver exit of 0 includes the expected SIV rejections. On a normal
project, use the exit code from `siv run` itself for enforcement.

## Which rules transfer?

- **Tests need stable identities.** Four duplicate names in the sampled
  CPython and PyTorch trees covered distinct bodies. Review whether
  decorators or custom discovery preserve both. Compare against the
  [Go example](go/README.md), where the invisible test is in the wrong file.
  In the [comparison with Ruff](python/README.md#would-a-linter-catch-this),
  F811 found all four locations when told to ignore suppressions. Keep
  a linter that already enforces the exact convention you need.
- **Workspace boundaries are policy.** The generic Cargo check flagged
  29 Rerun examples. Rerun's own checker deliberately excludes them.
  [Narrowing the binder](rust/README.md) left 145 subjects and still caught
  the edit. In the other direction, omitting one pnpm provider created
  two false positives. Check both selected files and subjects.
- **Separate portable requirements from project decisions.** A
  [second consumer](../production/README.md#can-the-ui-rules-travel)
  applies two gallery rules to a different UI library. One
  file failed the naming check even though a test already imported it.
- **Trace the effect across files.** Start with the
  [workspace dependency rule](typescript/policy/rules/workspace_links.siv)
  to match a consumer to a provider. Use [reachability](java/policy/rules/no_cycles.siv)
  when the reason a change fails can be several files away. The Maven
  example omits dependencies with managed versions. On Maven's own tree
  it checked zero subjects, so that run is outside the 49.
- **Keep the model stable across languages.** The very same
  [cycle rule](java/policy/rules/no_cycles.siv) accepts two kinds of input.
  The Maven adapter includes test dependencies. The
  [Cargo adapter](rust-cycles/README.md) omits development edges because
  Cargo allows cycles through them. Try
  `python3 examples/field/survey/run.py --repo rust-lang/cargo`
  to see the cycle and lint checks applied to one tree.

## Apply the same process with an agent

Use [discover-rules](../../../skills/discover-rules/SKILL.md) to identify
an existing decision in documentation, a test, or a review. Ask the agent
to show a counterexample before turning a convention into a requirement.
[Create the rule](../../../skills/create-rule/SKILL.md) with an allowed
case and a rejection naming the exact subject. [Extract the facts](../../../skills/create-extractor/SKILL.md)
from the narrowest reliable source. [Apply the rule](../../../skills/apply-rule/SKILL.md)
on one target. Show the names of excluded subjects, try a fault in a
disposable copy and restore it. Decide with the owner which findings should
block CI.

## How much code for the first check?

For Python the rule itself fits in a few lines. Counting the model,
extractor, configuration and tests gives a more realistic starting point.
Here are physical line counts including blanks and comments for these
examples. These sizes depend on what can be reused.

| Check | Extractor | Ruleset | Project | Tests and examples |
|---|---:|---:|---:|---:|
| Python test names | 66 | 23 | 15 | 209 |
| Go filenames | 154 | 25 | 9 | 176 |
| Rust lint choices | 142 | 30 | 13 | 186 |
| JS and TS links | 132 | 39 | 15 | 279 |
| Maven cycles | 165 | 24 | 14 | 349 |
| Cargo cycles | 160 | Shared with Maven | 14 | 175 |

Each column counts tracked files under the corresponding example.
The first three cover `extractor/`, `policy/` and `siv/`, including
schemas, manifests and bindings. We counted `l2/`, `integration/`,
`fixture/` and `case.py` in the last column. We excluded Markdown
and the shared drivers. Using another adapter for the same cycle rule
cost 160 lines of extraction even with no change to the rule.

For the cost of scaling that process beyond one check, see the
[production setup with 210 rules](../production/README.md).
