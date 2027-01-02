# Replays on 49 public repositories

**51 trials, 51 detected edits, 51 successful restorations.** One edit
could affect other files. The 77 added findings include all affected
declarations. There were 33 findings on the unmodified snapshots.
The [historical comparisons](history.md) use actual changes by maintainers.
They are separate from these counts.

| Observation on the original sources | What to do with it |
|---|---|
| [One duplicate test name in CPython and three in PyTorch](python/README.md) | A later definition can replace a different test. [Ruff also caught all four](python/README.md#would-a-linter-catch-this) when configured to ignore file-level suppressions. |
| [29 missing lint tables in Rerun](rust/README.md) | All 29 were unpublished examples. The project explicitly exempts them. Narrow the scope before adopting this policy. |
| [No Maven cycles under the selected version conventions](java/README.md) | Only 3,999 of 13,738 direct dependency declarations qualified. A separate check on Maven itself had zero applicable subjects and is excluded. |

**Scope.** Across the 49 pinned archives we counted 470,910 regular files
(4,694,012,717 bytes). We selected 39,855 files (396,352,974 bytes).
22 repositories contained at least 5,000 regular files, including 13
with at least 10,000.
Cargo and Ruff provided the same inputs to two policies. We counted
their bytes and files once and recorded both trials. These are source
snapshots. They exclude Git history, untracked outputs and symlinks.
Most projects supplied only a particular test tree or manifests. This is
a purposive sample of projects where the rule applies. It cannot measure
general adoption, defect rates, precision or recall.

## Read a row

The project links pin the original GitHub tree. **Files** counts regular
archive files, **MiB** their combined uncompressed size and **Input**
the files selected by the example. Subjects belong to the original run.
**Found** counts findings before the edit. **New** counts only those
added by the edit. The last three columns are median elapsed milliseconds
for a fresh project cache, a repeat and a one-file edit. A language heading
links to the selector, edits and limitations.

[Download the measurements](measurements.csv) for exact sizes, input
digests, changed files, the first expected new finding, edited populations
and medians including bypass and restoration. For all locations and
expected IDs see the linked case files. [Run the examples](README.md).

## [Go · test entry points](go/README.md)

[8 pinned edits](go/case.py) · 35,815 subjects · 8 new findings

| Repository | Files | MiB | Input | Subjects | Found | New | Cold | Repeat | Edit |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| [containerd/containerd](https://github.com/containerd/containerd/tree/304ee0bcce0dbba6dde8ac632e985b05bdd71a44) | 6,886 | 58.4 | 1,504 | 1,552 | 0 | 1 | 388 | 71 | 122 |
| [etcd-io/etcd](https://github.com/etcd-io/etcd/tree/ebc79446e22b1771bc940bc5833cb7f5ecf01383) | 1,513 | 15.7 | 1,097 | 1,765 | 0 | 1 | 333 | 59 | 109 |
| [gohugoio/hugo](https://github.com/gohugoio/hugo/tree/d423ec6a193aeee28215aeec1f475841c80a5318) | 2,779 | 29.4 | 978 | 2,367 | 0 | 1 | 423 | 60 | 111 |
| [grafana/loki](https://github.com/grafana/loki/tree/49cc52b0b7befa0cfe660dafc47edb05f843e831) | 17,043 | 324.0 | 2,733 | 5,668 | 0 | 1 | 1,504 | 103 | 256 |
| [kubernetes/kubernetes](https://github.com/kubernetes/kubernetes/tree/3d1b70f3f7e760cedf88d855849d48dfcde72bcf) | 32,129 | 276.8 | 13,904 | 15,465 | 0 | 1 | 4,020 | 370 | 814 |
| [moby/moby](https://github.com/moby/moby/tree/21e3f5ed3f80b7a60086050a725a130227d4bffc) | 13,594 | 108.5 | 2,383 | 2,938 | 0 | 1 | 778 | 127 | 201 |
| [opentofu/opentofu](https://github.com/opentofu/opentofu/tree/bccaba5683f568cbf3f821d05606c2e945e2be6d) | 5,202 | 23.8 | 1,948 | 3,460 | 0 | 1 | 736 | 78 | 165 |
| [prometheus/prometheus](https://github.com/prometheus/prometheus/tree/62fc2b1837608d83053f563e3159e87fc01ddba9) | 1,806 | 31.0 | 794 | 2,600 | 0 | 1 | 761 | 68 | 118 |

## [Python · test definitions](python/README.md)

[10 pinned edits](python/case.py) · 140,020 subjects · 10 new findings

| Repository | Files | MiB | Input | Subjects | Found | New | Cold | Repeat | Edit |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| [django/django](https://github.com/django/django/tree/9e7cc2b628fe8fd3895986af9b7fc9525034c1b0) | 6,881 | 42.7 | 1,255 | 16,328 | 0 | 1 | 3,946 | 137 | 652 |
| [pandas-dev/pandas](https://github.com/pandas-dev/pandas/tree/2cc37625532045f4ac55b27176454bbbc9baf213) | 1,588 | 21.5 | 1,061 | 17,907 | 0 | 1 | 5,787 | 113 | 550 |
| [python/cpython](https://github.com/python/cpython/tree/55fee9cf216abe4ec0d1139f94b1930fbd0c7644) | 4,734 | 97.4 | 764 | 23,927 | 1 | 1 | 7,089 | 151 | 774 |
| [scikit-learn/scikit-learn](https://github.com/scikit-learn/scikit-learn/tree/5194440b5d41e73ff436c45e35aa1476223f753c) | 1,472 | 20.9 | 295 | 5,059 | 0 | 1 | 1,933 | 93 | 322 |
| [pytest-dev/pytest](https://github.com/pytest-dev/pytest/tree/8d99211f0ce3927eb7ee579f7b4f969da06dc787) | 607 | 5.9 | 111 | 2,249 | 0 | 1 | 625 | 73 | 235 |
| [matplotlib/matplotlib](https://github.com/matplotlib/matplotlib/tree/8b8272945441b74d5dd7b5815c88a49608b8926d) | 4,410 | 60.3 | 93 | 2,687 | 0 | 1 | 1,020 | 78 | 258 |
| [scipy/scipy](https://github.com/scipy/scipy/tree/4d3dcc103612a2edaec7069638b7f8d0d75cab8b) | 3,060 | 77.1 | 369 | 10,959 | 0 | 1 | 3,760 | 118 | 417 |
| [pytorch/pytorch](https://github.com/pytorch/pytorch/tree/e2d141dbde55c2a4370fac5165b0561b6af4798b) | 16,542 | 150.9 | 937 | 24,614 | 3 | 1 | 11,894 | 192 | 1,120 |
| [home-assistant/core](https://github.com/home-assistant/core/tree/7aa6c8b941008047221be8ef39d772858cb6061d) | 20,825 | 119.4 | 5,307 | 29,445 | 0 | 1 | 12,197 | 326 | 1,215 |
| [numpy/numpy](https://github.com/numpy/numpy/tree/0532af47d6a815298b7841de00bdbc547104b237) | 2,317 | 34.0 | 206 | 6,845 | 0 | 1 | 2,608 | 105 | 327 |

## [Rust · workspace lint choices](rust/README.md)

[9 pinned edits](rust/case.py) · 793 subjects · 9 new findings

| Repository | Files | MiB | Input | Subjects | Found | New | Cold | Repeat | Edit |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| [apache/datafusion](https://github.com/apache/datafusion/tree/d3c357d36c0d046d6e5f10c73ae9fb518bf86a46) | 3,842 | 61.7 | 52 | 51 | 0 | 1 | 254 | 62 | 212 |
| [astral-sh/ruff](https://github.com/astral-sh/ruff/tree/77fde8a7b75657f4f406f9576d02bc00b9391637) | 9,564 | 93.6 | 58 | 56 | 0 | 1 | 209 | 88 | 372 |
| [astral-sh/uv](https://github.com/astral-sh/uv/tree/26bb5c78b06c26b55bf29f766eeb5ab703ad0f1d) | 1,936 | 41.6 | 94 | 91 | 0 | 1 | 250 | 68 | 241 |
| [bevyengine/bevy](https://github.com/bevyengine/bevy/tree/b75b68ad83f3418e1d5d8055312f72b01b346c1e) | 3,414 | 87.6 | 104 | 89 | 0 | 1 | 260 | 63 | 232 |
| [rerun-io/rerun](https://github.com/rerun-io/rerun/tree/5283a98b9479931e5fe5038394fc71a1202e1867) | 9,967 | 53.1 | 176 | 174 | 29 | 1 | 353 | 78 | 441 |
| [rust-lang/cargo](https://github.com/rust-lang/cargo/tree/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b) | 2,988 | 17.7 | 660 | 28 | 0 | 1 | 403 | 120 | 251 |
| [rust-lang/rust-analyzer](https://github.com/rust-lang/rust-analyzer/tree/fbe7817207cf3e3163db4a1255bd5fad30cf91bd) | 2,401 | 21.2 | 51 | 46 | 0 | 1 | 443 | 74 | 237 |
| [tokio-rs/tokio](https://github.com/tokio-rs/tokio/tree/a5f315c9d0f1b2ab1e382e5db2bcfbf680f964b7) | 900 | 6.4 | 13 | 10 | 0 | 1 | 225 | 74 | 169 |
| [zed-industries/zed](https://github.com/zed-industries/zed/tree/a83ce67129ca2ba66addf5f5707cd2aa775f9f5b) | 3,801 | 79.3 | 256 | 248 | 0 | 1 | 363 | 66 | 270 |

## [JS and TS · required workspace links](typescript/README.md)

[14 pinned edits](typescript/case.py) · 2,263 subjects · 20 new findings

| Repository | Files | MiB | Input | Subjects | Found | New | Cold | Repeat | Edit |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| [babel/babel](https://github.com/babel/babel/tree/746ae8e7960b060e475485ad8c7725f6c59a2c54) | 32,761 | 42.3 | 157 | 325 | 0 | 1 | 384 | 91 | 263 |
| [expo/expo](https://github.com/expo/expo/tree/d902f0a46a889682af66b1e1c91fc211e3c963ba) | 25,042 | 333.6 | 147 | 133 | 0 | 1 | 289 | 72 | 211 |
| [facebook/docusaurus](https://github.com/facebook/docusaurus/tree/bcf897286ce6c5a834f8735464f89c20532af552) | 4,439 | 54.3 | 40 | 171 | 0 | 1 | 232 | 67 | 215 |
| [jestjs/jest](https://github.com/jestjs/jest/tree/b7433ba6f908c1e9d5466659bf484ee2bc3b3062) | 4,367 | 36.9 | 55 | 216 | 0 | 1 | 244 | 71 | 175 |
| [nuxt/nuxt](https://github.com/nuxt/nuxt/tree/8720ffc5b40f671583322472cfa5b943f85a9cdd) | 3,512 | 17.0 | 12 | 14 | 0 | 1 | 190 | 80 | 146 |
| [pnpm/pnpm](https://github.com/pnpm/pnpm/tree/aeb7bc0c3cf8ab55a3d5524d8abde7f1f3370128) | 2,746 | 10.6 | 187 | 866 | 0 | 2 | 535 | 80 | 480 |
| [radix-ui/primitives](https://github.com/radix-ui/primitives/tree/c86dc05ec93f24ef1a1475d551124abd7335365a) | 857 | 5.7 | 64 | 305 | 0 | 1 | 284 | 71 | 166 |
| [storybookjs/storybook](https://github.com/storybookjs/storybook/tree/a1617d02954bf317f698838ce85a074c2610a45f) | 9,955 | 119.2 | 49 | 45 | 0 | 1 | 210 | 100 | 158 |
| [TanStack/query](https://github.com/TanStack/query/tree/3412fe3f76f9b7915cf3477427fd3e3f4b059e13) | 5,621 | 35.4 | 28 | 25 | 0 | 6 | 224 | 97 | 222 |
| [typescript-eslint/typescript-eslint](https://github.com/typescript-eslint/typescript-eslint/tree/cfc69c9b431855ffd3e66d5b55550276a4e2b4f1) | 7,792 | 24.6 | 19 | 32 | 0 | 1 | 244 | 76 | 165 |
| [vercel/next.js](https://github.com/vercel/next.js/tree/b2d8f971ad37c77e5522db419c5b1cc379320061) | 37,814 | 156.4 | 21 | 2 | 0 | 1 | 230 | 84 | 209 |
| [vitest-dev/vitest](https://github.com/vitest-dev/vitest/tree/6d97ff3ac50fc00a3887efaf8387c33e9a27b44e) | 3,484 | 36.3 | 14 | 14 | 0 | 1 | 216 | 83 | 166 |
| [vuejs/core](https://github.com/vuejs/core/tree/0c2f8ee9c670dc13819e970dd80ad45abd231d58) | 710 | 6.7 | 17 | 23 | 0 | 1 | 197 | 77 | 153 |
| [yarnpkg/berry](https://github.com/yarnpkg/berry/tree/195744d1cae6ff97a12374f0d8c1694f6b7ef8a5) | 3,670 | 184.8 | 45 | 92 | 0 | 1 | 229 | 71 | 197 |

## [Maven · build order](java/README.md)

[8 pinned edits](java/case.py) · 3,999 subjects · 24 new findings

| Repository | Files | MiB | Input | Subjects | Found | New | Cold | Repeat | Edit |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| [apache/camel](https://github.com/apache/camel/tree/866f70758d2765632a945689a7ba7aaa197461b4) | 47,887 | 399.0 | 764 | 956 | 0 | 3 | 807 | 94 | 924 |
| [apache/druid](https://github.com/apache/druid/tree/2d29b3804d35d9744cf6c0cf26bced43de5f33c7) | 17,094 | 235.6 | 81 | 374 | 0 | 3 | 473 | 66 | 312 |
| [apache/dubbo](https://github.com/apache/dubbo/tree/2e7f28f7adbaef8744c477dd5befb5e60ea2c1b9) | 5,250 | 24.6 | 121 | 425 | 0 | 3 | 359 | 75 | 300 |
| [apache/flink](https://github.com/apache/flink/tree/3e09a07c62b13fa1255c43467f140be74261f4ae) | 27,987 | 205.1 | 174 | 609 | 0 | 3 | 580 | 84 | 446 |
| [apache/hive](https://github.com/apache/hive/tree/ed3c9d0853c5fbb8b9176053c93460ae0b5657db) | 22,910 | 319.2 | 82 | 179 | 0 | 3 | 343 | 82 | 278 |
| [apache/shardingsphere](https://github.com/apache/shardingsphere/tree/32b85d3af1a3de7fbbe3d2020cde1d27e0199e36) | 17,510 | 167.0 | 451 | 1,102 | 0 | 3 | 530 | 95 | 491 |
| [apache/zeppelin](https://github.com/apache/zeppelin/tree/a3e798a557805c36d5cf337cd20e4e1d6f4a7e37) | 2,889 | 73.6 | 59 | 33 | 0 | 3 | 255 | 117 | 197 |
| [netty/netty](https://github.com/netty/netty/tree/7f141a0f681efd9428b69dfa6928ef657c802993) | 4,412 | 28.9 | 65 | 321 | 0 | 3 | 282 | 66 | 253 |

## [Cargo · build order](rust-cycles/README.md)

[2 pinned edits](rust-cycles/case.py) · 358 subjects · 6 new findings

| Repository | Files | MiB | Input | Subjects | Found | New | Cold | Repeat | Edit |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| [rust-lang/cargo](https://github.com/rust-lang/cargo/tree/f4ff71ccbdaaa1ab8c5f1c317ef29b2d4ce8a96b) | 2,988 | 17.7 | 660 | 33 | 0 | 4 | 742 | 152 | 495 |
| [astral-sh/ruff](https://github.com/astral-sh/ruff/tree/77fde8a7b75657f4f406f9576d02bc00b9391637) | 9,564 | 93.6 | 58 | 325 | 0 | 2 | 374 | 79 | 346 |

## What does the cache buy?

All 153 unchanged repeats finished sooner than the initial run in the
same temporary project. A one-file edit was a different story. We compared
the median time of an ordinary run on the edit with the median time of
`--no-cache` on that same edit. The ordinary run was faster in all 18
Go and Python trials. The bypass was faster in the other 33 trials.

For instance, the Kubernetes edit took 814 ms with reuse and 5,277 ms
without it. The TanStack Query edit took 222 ms with reuse and 122 ms
without it. Both extractors work per file. The first selected 13,904
files and the second selected 28 manifests. The timing covers the
whole command, including work to update the cache. A single extracted
scope cannot tell you how long the command will take.

In this series the bypass always ran second. That ordering could favor
it. Filesystem caches and competing workloads also affect these times.

### Does the order explain the difference?

We repeated one trial per adapter in four new temporary projects per
trial. Each pair used identical edited bytes. Rounds one and four ran
the ordinary check first. Rounds two and three ran the bypass first.
The same assertions checked the findings, extraction counts and restored
result in both orders. These 24 observations are separate from the
main survey. Times below are medians in milliseconds across four rounds.

| Snapshot and check | Ordinary edit | Cache bypass | Ordinary faster when first | Ordinary faster when second |
|---|---:|---:|---:|---:|
| Kubernetes, test filenames | 629 | 2,973 | 2 of 2 | 2 of 2 |
| CPython, test names | 663 | 5,640 | 2 of 2 | 2 of 2 |
| Cargo, lints | 233 | 135 | 0 of 2 | 0 of 2 |
| TanStack Query, workspace links | 141 | 75 | 0 of 2 | 0 of 2 |
| Dubbo, cycles | 262 | 142 | 0 of 2 | 0 of 2 |
| Cargo, cycles | 510 | 456 | 0 of 2 | 0 of 2 |

The direction held in all 24 comparisons. In one Cargo cycle pair
the difference was only 0.35 ms, well within normal variation.
Reversing the order helps test one possible explanation. It does not
isolate which cache operation accounts for the difference. Keep the
cache on for ordinary work and measure both edits and repeats on
your inputs before tuning it.

See the [individual rows](order-times.csv). To reverse the normal order
on one snapshot, add `--bypass-first` to the driver command. For example,
run these commands from the SIV source checkout with network access.

```bash
python3 examples/field/survey/run.py --repo TanStack/query
python3 examples/field/survey/run.py --repo TanStack/query --bypass-first
```

## How to audit a trial

1. Check the revision in the archive metadata and copy only the selected
   regular files to a new project. For each selected path, compute the
   SHA-256 of its raw bytes. The input digest hashes the concatenation of
   each UTF-8 relative path, a NUL byte and that file’s binary digest in
   sorted path order. The driver checks this digest against the measurement
   table before starting SIV. This distinguishes two trees with the same file count.
2. Check the model with Z3, certify the extractor and ruleset, and run
   any project integration cases. Those commands, network transfer and
   building the local Go extractor are outside the recorded times.
3. Time each invocation of `siv run --profile --format json` from Python
   using a monotonic clock. Include subprocess startup, report transfer
   and JSON decoding. The first run starts with no cached verification
   of the selected inputs. The next extracts zero scopes.
4. Confirm exactly one file changed. Check the exit code, logical status,
   file and subject counts, rule, exact finding IDs, files and lines.
   Assert one scope was extracted. For a target-wide extractor that
   can mean processing all selected files.
5. Repeat the edited run with `--no-cache`. Check verdicts, populations,
   full finding records and emitted entity and relation counts. Restore
   the inputs and demand the original results. The driver exits nonzero
   if an expectation fails, even when SIV itself returns success.

Each time is the **median of three observations** in separate temporary
projects. The [153 individual rows](trial-times.csv) cover five timed
commands each. The three rounds agreed on the inputs, subject counts,
findings, locations and scope counts for all 51 trials. The last two
rounds checked the previously recorded input digests. We selected the
same revisions each time.

We measured on a shared Linux x86-64 worker with a
four-CPU quota and a 16 GiB memory limit. We used a release build of
[SIV 9f08fe6](https://github.com/matrujillo10/siv/tree/9f08fe6f8d7d2203fc86689c2b8efa4829cefb10),
Z3 4.15.4, Python 3.12.14 and Go 1.26.12. The default solver scope was
six. Other work ran concurrently. We did not flush filesystem caches.
A repeat can cost more than an edit on small inputs. These numbers give
an order of magnitude for these particular rules on these inputs.
Do not rank projects or infer the cost of checking an entire application
from a manifest-only run.

For repeated trials with several changes and process memory, see the
[production workload measurements](../production/measurements.md).
