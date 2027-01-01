# Measuring full projection

`projection.py` exercises two release builds against the same generated
project with a warm extraction cache. Build each revision in a separate
worktree or save the first binary before rebuilding. From the checkout
containing the probe, use Linux with Python 3 and Z3 available.

```sh
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo build --locked --release -p siv-cli
python3 crates/siv-cli/benches/projection.py /tmp/reference/siv target/release/siv \
  --nodes 120000 --shape scatter --runs 4
```

Each node has two attributes and a long string ID. A third of the nodes
also belong to a subset. The ring has one edge per node except the first.
The scatter graph alternates one and two destinations with a deterministic
stride and also omits the first edge. Two rules check outgoing and incoming
edges. The missing edge ensures a nonempty finding with a source location.

The probe compares each exit code and the complete JSON report against the
initial cold result. Only build information, timings and reuse flags are
excluded. Use binaries with the same solver policy. A skipped L1 check and
a successful one are different results.

Before timing, the probe deletes only the verification record in its
temporary project's SQLite store when present. It requires warm extraction,
a full projection including relation writes, and live SQL for both rules.
It reports evaluation separately from projection. Solver reuse stays enabled.
The first binary alternates each round. CPU includes user and system time
from `wait4`. Peak is the highest CLI RSS in each series. It excludes the
initial extraction and is not a combined process-tree budget. The
`write_relations` measurement includes the cost of building both covering
indexes after copying all edges. It is part of binding and wall time.

## One controlled comparison

Both binaries used revision `17d42d7`, with just the relation index build
moved on the second. Linux x86_64, Rust 1.95.0, SQLite 3.55.0 and the release
settings above. Times are medians (min–max). All measured exit codes and
normalized reports matched, including the deliberate violations.

| Nodes and shape | Index build | Runs | Relations ms | Binding ms | CPU ms | Wall ms | Peak MiB |
|---|---|---:|---:|---:|---:|---:|---:|
| 120,000 ring | per row | 4 | 279.8 (226.4–399.0) | 1,995.1 (1,652.4–2,220.7) | 2,438.5 (2,248.3–2,674.8) | 2,447.2 (2,262.5–2,685.5) | 223.1 |
| 120,000 ring | bulk | 4 | 276.4 (214.5–419.0) | 1,812.7 (1,717.8–1,907.1) | 2,254.1 (2,147.8–2,412.6) | 2,265.1 (2,154.2–2,424.6) | 224.9 |
| 120,000 scatter | per row | 4 | 1,002.0 (945.6–1,529.1) | 2,766.2 (2,663.9–3,517.0) | 3,447.7 (3,345.7–4,228.9) | 3,464.6 (3,351.9–4,280.2) | 253.4 |
| 120,000 scatter | bulk | 4 | 420.9 (350.0–493.5) | 2,460.1 (2,109.6–2,603.4) | 2,998.7 (2,754.2–3,211.7) | 3,114.3 (2,765.3–3,328.3) | 255.0 |
| 200,000 scatter | per row | 3 | 9,544.5 (6,121.2–13,412.8) | 25,273.1 (15,894.9–27,124.6) | 10,388.6 (10,012.9–10,802.4) | 30,282.1 (19,694.2–30,622.9) | 407.3 |
| 200,000 scatter | bulk | 3 | 2,676.2 (2,615.6–5,604.6) | 16,034.3 (13,867.1–20,975.2) | 9,540.2 (9,216.2–9,607.7) | 21,529.3 (20,220.3–26,836.0) | 406.8 |
| 24,000 ring | per row | 6 | 45.7 (42.7–55.1) | 323.9 (296.0–334.5) | 434.4 (399.3–452.5) | 441.6 (405.0–457.9) | 57.3 |
| 24,000 ring | bulk | 6 | 59.5 (40.4–95.4) | 448.6 (327.9–489.7) | 555.0 (443.1–642.8) | 564.9 (449.9–648.3) | 59.0 |
| 24,000 ring pinned | per row | 10 | 69.8 (41.1–74.7) | 464.3 (312.4–524.1) | 599.5 (410.8–675.7) | 604.6 (415.6–681.2) | 57.3 |
| 24,000 ring pinned | bulk | 10 | 54.8 (38.4–140.8) | 414.5 (312.8–586.6) | 552.7 (422.7–676.9) | 577.3 (428.1–728.0) | 58.9 |
| 24,000 scatter | per row | 6 | 154.9 (130.0–234.1) | 504.7 (429.7–722.5) | 653.3 (563.7–868.6) | 659.7 (568.9–875.6) | 63.3 |
| 24,000 scatter | bulk | 6 | 67.1 (64.7–130.9) | 392.5 (351.2–595.7) | 542.6 (484.3–703.3) | 555.2 (494.0–736.3) | 65.0 |

On scattered keys the median relation cost fell in both initial sizes. At 120,000 nodes
the scatter case wrote 179,999 edges and used under 2 MiB additional peak RSS.
The 120,000-node ring showed little change in the median relation cost.
The smaller ring regressed in the first series. A second run of ten pairs
pinned to a single CPU (`taskset -c 2` before Python) did not repeat that
regression. It ran alongside a single-job test build. Even with a warm
cache the host varied substantially. Recheck on representative inputs,
especially when most edges already arrive in index order.

The 200,000-node case with 299,999 edges was an additional functional and
memory check. It ran pinned on a shared, busy host, with three pairs instead
of four. Do not use its wall times as a latency estimate. All six normalized
reports matched and the warm candidate used at most 407 MiB of CLI RSS.
