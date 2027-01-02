# What did SIV catch before the fix?

At PostHog, two serializer fields fetched related objects just to read
their IDs. In Bitnami’s etcd chart, enabling backups changed which pods
counted toward the disruption budget. We ran SIV on both sides of these
changes and nine other upstream fixes.

We selected changes relevant to each rule. All 11 parents had findings.
Nine fixes cleared them. Two cleared only some. This is independent of
the [51 controlled edits](results.md) and says nothing about how often
these issues occur or whether these teams use SIV.

## 11 upstream changes

Each row links the upstream change, the exact parent and the exact
changed commit. **Files** counts inputs selected per commit. The two
columns for each run show first and repeat times in milliseconds.
Violations count individual findings. One cause can explain several.

| Case | Upstream | Files | Subjects | Violations | Before | First / repeat (ms) | After | First / repeat (ms) |
|---|---|---:|---:|---:|---|---:|---|---:|
| `posthog` | [PostHog #111265](https://github.com/PostHog/posthog/pull/111265) | 18 | 5 → 3 | 2 → 0 | [96dde23](https://github.com/PostHog/posthog/tree/96dde23a89940960fbae14ce554409c4406e03db) | 240 / 61 | [6f32861](https://github.com/PostHog/posthog/tree/6f32861014f661dcb6c4952795a32f96ed48418d) | 235 / 72 |
| `etcd` | [Bitnami etcd #17001](https://github.com/bitnami/charts/pull/17001) | 3 | 1 → 1 | 1 → 0 | [8efe67a](https://github.com/bitnami/charts/tree/8efe67ae24e45af40c474317a2d9718d5150978f) | 98 / 40 | [6aa39d8](https://github.com/bitnami/charts/tree/6aa39d84cbe4cb887123d290298649dcca9e47a9) | 116 / 40 |
| `worker` | [Open Wearables #2228](https://github.com/the-momentum/open-wearables/pull/2228) | 33 | 34 → 34 | 1 → 0 | [210a7f1](https://github.com/the-momentum/open-wearables/tree/210a7f127fe026dd0cd1ea7f746dbf5553cd821c) | 188 / 87 | [d193e8d](https://github.com/the-momentum/open-wearables/tree/d193e8d5663c1718ee41a47975757cb8e12d33a1) | 223 / 86 |
| `dubbo` | [Apache Dubbo #10259](https://github.com/apache/dubbo/pull/10259) | 106 | 195 → 194 | 8 → 0 | [f48fbd8](https://github.com/apache/dubbo/tree/f48fbd829e256e6a7d0ee0f876a9e824abeb9e2e) | 273 / 61 | [b5e7598](https://github.com/apache/dubbo/tree/b5e7598a2d01111cf6e9e7b5c0a7f57581de4d37) | 233 / 61 |
| `cpython` | [CPython #132516](https://github.com/python/cpython/pull/132516) | 1 | 262 → 262 | 1 → 0 | [4865c09](https://github.com/python/cpython/tree/4865c09cf3055de2f69abda27c9e971b0fcf98bd) | 256 / 72 | [45c447b](https://github.com/python/cpython/tree/45c447bf91ffabe4c0ba6d18f37d4e58925d5c91) | 282 / 69 |
| `evervault` | [Evervault JS #1102](https://github.com/evervault/evervault-js/pull/1102) | 41 | 13 → 11 | 7 → 5 | [a37fde1](https://github.com/evervault/evervault-js/tree/a37fde1de4061fac1a84156e8674a8b643c7a997) | 210 / 60 | [139dd58](https://github.com/evervault/evervault-js/tree/139dd58ae6d85bba9f3c7d07b9911b7a4416d65c) | 177 / 65 |
| `bevy` | [Bevy #26557](https://github.com/bevyengine/bevy/commit/5aa1a5107a3c1102c9d419dc2d66b8c23cc87274) | 104 | 89 → 89 | 1 → 0 | [808991d](https://github.com/bevyengine/bevy/tree/808991dfc5f6ce54ec39b2f20c2bf880df9e2f71) | 241 / 65 | [5aa1a51](https://github.com/bevyengine/bevy/tree/5aa1a5107a3c1102c9d419dc2d66b8c23cc87274) | 289 / 64 |
| `datafusion-20577` | [Apache DataFusion #20577](https://github.com/apache/datafusion/pull/20577) | 50 | 48 → 48 | 7 → 2 | [c63ca33](https://github.com/apache/datafusion/tree/c63ca330d7ae5a2e9e053c5fdf017b500b3e1c21) | 198 / 60 | [7ef62b9](https://github.com/apache/datafusion/tree/7ef62b988d19c75e737b57f1491cfc1cd9222466) | 242 / 67 |
| `datafusion-24076` | [Apache DataFusion #24076](https://github.com/apache/datafusion/pull/24076) | 51 | 49 → 49 | 3 → 0 | [d813358](https://github.com/apache/datafusion/tree/d813358848a555474a7af25c79ead10ba1c68cac) | 217 / 67 | [c1366b5](https://github.com/apache/datafusion/tree/c1366b554994b8ae99bbbe2cfd38abda8bf98cea) | 226 / 61 |
| `uv` | [uv #4329](https://github.com/astral-sh/uv/pull/4329) | 38 | 35 → 35 | 6 → 0 | [b8c0391](https://github.com/astral-sh/uv/tree/b8c039166754e7906ca36ca356b7df8481c576b5) | 232 / 59 | [c996e8e](https://github.com/astral-sh/uv/tree/c996e8e3f3194f186237fd083f1587d938d25f7d) | 186 / 59 |
| `gotop` | [gotop filename change](https://github.com/nindalf/gotop/commit/3510e2403cc4b9aa3fdf950e94aaa0782326b57f) | 7 | 8 → 8 | 4 → 0 | [52fe6f2](https://github.com/nindalf/gotop/tree/52fe6f2ad88603290b52de19e9a3441a54e17ef2) | 88 / 54 | [3510e24](https://github.com/nindalf/gotop/tree/3510e2403cc4b9aa3fdf950e94aaa0782326b57f) | 113 / 49 |

## Replay a change

From the SIV checkout use the [source CLI](../README.md#select-the-source-cli),
Python 3.12 and Z3. Review the local examples first. The driver downloads
the pinned archives and selects only the files required by the check.
The PostHog archives are large. The driver does not start the applications.

```bash
python3 examples/field/survey/history.py posthog --cli
python3 examples/field/survey/history.py worker
python3 examples/field/survey/history.py dubbo --measure
```

Use any case name in the first column. For `gotop`, add Go 1.20+.
For `etcd` or `--all`, put Helm 3.19.0 and `siv-extract-k8s` on the path.
The chart replay renders verified inputs locally. No cluster is needed.

```bash
python3 examples/field/survey/history.py --all
python3 examples/field/survey/history.py --all --measure > timings.csv
```

The [driver](history.py) checks the archive revision, selected paths and
bytes. It certifies the local packages, runs their integration scenarios
where present and compares the subjects, locations and exit status to
[the recorded evidence](history.json). The default replay switches
commits without dropping the cache. It repeats each side with and without
cache reuse. Exit 0 means the results matched the evidence, including
the expected violations. `--cli` shows both human reports from separate
fresh projects.

## Measurement method

[Raw observations](history-times.csv) contain five trials per commit,
110 in total. Each trial had a new project directory and three calls.

1. Time `siv run --profile --format json` with a fresh project cache.
2. Time the same command on unchanged inputs.
3. Repeat with `--no-cache`. Check extraction counts, graph sizes, rule
   outcomes and the complete findings against the first two runs.

The timer includes process startup, verification and parsing the JSON
response. It excludes the download, build, input preparation, Helm
rendering, `siv check`, certification and integration tests. First runs
start with empty SIV caches, but the OS page cache can be warm. Each
number is the median of five elapsed times, rounded to the nearest
millisecond. The repeat is on the same commit. It does not time a change.

We used the [release build of SIV 5392722](https://github.com/matrujillo10/siv/tree/5392722ce6a4650474290e6c82d0292f25860e71)
and its Kubernetes extractor with the examples in this checkout on a shared Linux x86-64 host
with a Xeon Platinum 8573C, four CPUs of quota and 16 GiB of memory.
Python 3.12.14, Z3 4.15.4 and Go 1.26.12 were on the path. These are
observations on the selected files and this host.

### Two foreign keys and one list endpoint

In [PostHog’s Django app](django/README.md) the original serializer
loaded two nodes per edge. Its queryset joined a different relation.
Reading ID columns directly removed both offending accesses while three
other reads stayed in scope. A separate, runnable Django control checks
that response data stays identical as the query count changes.

### One selector, two kinds of pods

With backups off, [the etcd budget](etcd/README.md) covered the right pods.
Turning them on also selected jobs. Changing only the selector lost the
database pods. The complete fix added a component label on both sides.
Helm read the chart and the shared library from the same snapshot.
SIV received three rendered files on each side.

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
