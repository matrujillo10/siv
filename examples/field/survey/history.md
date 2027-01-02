# Would the same rule have caught a real problem?

Apache Dubbo removed a dependency to fix a build cycle. In the parent
revision, SIV pointed to **eight declarations on four loops**. All four
shared a single return edge. The revised graph had zero findings.

We replayed nine upstream changes and their parents. Eight use the
[five survey rules](README.md). One tests a separate
[worker startup rule](celery/README.md). We kept the policy and extractor fixed across
each pair. Seven changes cleared all findings in scope. Two cleared specific
findings while the wider check still failed. This is a separate
experiment from the [51 controlled edits](results.md).
We chose changes that looked relevant to each policy. The results cannot
tell us how often these problems occur.

## Replay a change

Use the [source CLI](../README.md#select-the-source-cli), Python 3.12 and
Z3 from the SIV checkout. Add Go 1.20+ for the filename check. These
commands download pinned GitHub archives and run only the local examples.

```bash
python3 examples/field/survey/history.py worker
python3 examples/field/survey/history.py dubbo
python3 examples/field/survey/history.py --all
```

The [driver](history.py) checks the revision, selected names and bytes,
certifies the extractor and rule packages, and compares the exact subjects
reported at each location. It keeps the cache when switching revisions,
then repeats the check with and without the cache. The driver exits 0
when all six executions per pair agree with the [recorded evidence](history.json).
A SIV `FAIL` in the parent is part of the expected result.

## Nine upstream changes

Use a name from the first column in place of `dubbo`. The input file count
was the same on each side of each pair. Subjects and findings show the
parent followed by the changed revision. A finding counts a declaration.

| Name | Upstream change | Selected files per revision | Subjects | Findings |
|---|---|---:|---:|---:|
| `worker` | [Open Wearables #2228](https://github.com/the-momentum/open-wearables/pull/2228) | 33 Python files | 34 → 34 | 1 → 0 |
| `dubbo` | [Apache Dubbo #10259](https://github.com/apache/dubbo/pull/10259) | 106 POMs | 195 → 194 | 8 → 0 |
| `cpython` | [CPython #132516](https://github.com/python/cpython/pull/132516) | 1 test file | 262 → 262 | 1 → 0 |
| `evervault` | [Evervault JS #1102](https://github.com/evervault/evervault-js/pull/1102) | 41 manifests | 13 → 11 | 7 → 5 |
| `bevy` | [Bevy #26557](https://github.com/bevyengine/bevy/commit/5aa1a5107a3c1102c9d419dc2d66b8c23cc87274) | 104 manifests | 89 → 89 | 1 → 0 |
| `datafusion-20577` | [Apache DataFusion #20577](https://github.com/apache/datafusion/pull/20577) | 50 manifests | 48 → 48 | 7 → 2 |
| `datafusion-24076` | [Apache DataFusion #24076](https://github.com/apache/datafusion/pull/24076) | 51 manifests | 49 → 49 | 3 → 0 |
| `uv` | [uv #4329](https://github.com/astral-sh/uv/pull/4329) | 38 manifests | 35 → 35 | 6 → 0 |
| `gotop` | [gotop filename change](https://github.com/nindalf/gotop/commit/3510e2403cc4b9aa3fdf950e94aaa0782326b57f) | 7 Go files | 8 → 8 | 4 → 0 |

### The test loaded a module that the worker missed

The task existed in both snapshots. An upstream test imported its module,
which can run the registration decorator before another test checks the
registry. From the task package initializer, SIV found no import path
to one definition. Adding only the name to `__all__` still failed in a
disposable copy. Adding just the import passed. The [worker replay](celery/README.md)
identifies the selected files, both controls and the limits of the model.

### One edge explains eight locations

Dubbo's configuration API depended on its registry API
[directly](https://github.com/apache/dubbo/blob/f48fbd829e256e6a7d0ee0f876a9e824abeb9e2e/dubbo-config/dubbo-config-api/pom.xml#L33)
and through the multicast, Nacos and ZooKeeper modules. The registry API
[depended back on the configuration API](https://github.com/apache/dubbo/blob/f48fbd829e256e6a7d0ee0f876a9e824abeb9e2e/dubbo-registry/dubbo-registry-api/pom.xml#L83-L87).
That last declaration closed one two-edge loop and three three-edge loops.

The [cycle rule](java/policy/rules/no_cycles.siv) asks whether a
dependency leads back to itself. It reports each affected declaration
once. The fix changed three POMs. Of the local edges selected by the
[adapter](java/README.md), only the return edge disappeared. A Maven
build can see more through version management, profiles and inheritance.

### One name hides a test

Two distinct methods on the same class had the same name in
[CPython's dataclass tests](https://github.com/python/cpython/blob/4865c09cf3055de2f69abda27c9e971b0fcf98bd/Lib/test/test_dataclasses/__init__.py#L3692-L3742).
The [Python rule](python/README.md) flagged the second definition at
line 3718. The [fix](https://github.com/python/cpython/blob/45c447bf91ffabe4c0ba6d18f37d4e58925d5c91/Lib/test/test_dataclasses/__init__.py#L3691-L3741)
added `_with_weakref` to its name. This is the same collision seen in
the survey's 3.12.11 release, here on the upstream development branch.
We counted it once in the survey. We did not run the CPython suite.

### A workspace link works locally and fails at installation

Evervault's [release note](https://github.com/evervault/evervault-js/blob/139dd58ae6d85bba9f3c7d07b9911b7a4416d65c/.changeset/rn-unpublished-dependencies.md#L5)
describes an installation failure caused by two unpublished dependencies.
The [React Native package](https://github.com/evervault/evervault-js/blob/a37fde1de4061fac1a84156e8674a8b643c7a997/packages/react-native-v2/package.json#L51-L59)
listed `shared` and `types` under `dependencies`. Both packages were private.
The [workspace rule](typescript/README.md) pointed to lines 56 and 58.
The [fix](https://github.com/evervault/evervault-js/blob/139dd58ae6d85bba9f3c7d07b9911b7a4416d65c/packages/react-native-v2/package.json#L58-L75)
moved both entries to `devDependencies`, preserving their version specifiers.

Of 41 manifests, only that one changed. The two findings disappeared.
The same five remained in `browser` and `ui-components`. We did not
verify how those packages ship. Installation behavior comes from the
maintainers' account. We only inspected the manifests.

### A partial fix still leaves a failing check

The [Cargo policy](rust/README.md) flags a missing `[lints]` table when
the root defines shared lints. An explicit local or empty table also
satisfies the default policy. These changes chose inheritance.
[Bevy's new example](https://github.com/bevyengine/bevy/blob/5aa1a5107a3c1102c9d419dc2d66b8c23cc87274/examples/large_scenes/zero_day/Cargo.toml#L26-L27)
and [six uv packages](https://github.com/astral-sh/uv/commit/c996e8e3f3194f186237fd083f1587d938d25f7d)
gained inheritance. The first DataFusion change fixed five members,
leaving `proto` and `proto-common` without lint tables. SIV still
returned exit 1. By the second change, a third member also lacked a
lint table. [All three opted in](https://github.com/apache/datafusion/commit/c1366b554994b8ae99bbbe2cfd38abda8bf98cea).
The two changes have different parents. Do not treat them as consecutive commits.

Without a record of the affected subjects, both results for the first
DataFusion change would just say `FAIL`. Keep that evidence during adoption.
Sometimes project owners deliberately exempt examples, as in [Rerun](rust/README.md).

### Identical bytes, different test selection

A small additional project outside the 49 illustrates a useful control.
In gotop, `uptime_tests.go` became `uptime_test.go`. Only the path
changed. The [Go filename check](go/README.md) found four test functions
in the wrong file before the change. All eight signatures remained in
scope afterward. The check establishes filename eligibility. Build tags,
compilation and execution still belong to the Go toolchain.
