# SQL plan experiments

Run `cargo test --release --locked -p siv-runner --lib sql_plan_experiments -- --ignored --nocapture`.
The opt-in test prints the SQLite version, graph descriptors, emitted SQL,
`EXPLAIN QUERY PLAN`, result cardinality, VM instruction count and six timings
in microseconds for each query. Alternative 0 is the control. Alternative 1
is the experiment. The code checks equality of every ordered row on warm-up
and every repetition, including source locations in finding queries. A count
alone would miss duplicate or displaced findings.

## Scope

The harness uses the real projected table definitions and indexes. It inserts
synthetic rows at this boundary, outside measured statements. The timer covers
preparation, execution and materialization in Rust, with the order of the two
alternatives alternating after warm-up. SQL lowering, ingestion, binding,
other rule queries and reporting are separate costs. In particular, improving
a violation lookup leaves any separate coverage tally to be paid.

Chains contain zero, 120 or 480 nodes. Cyclic graphs have 80 nodes and 40
or 80 outgoing neighbors per source. Every seventh source repeats one edge
to catch joins that accidentally multiply findings. Every other node is a
`Choice`. Every seventeenth node is a `Stop`. The distinct-key distribution
has one `Src` and about a third of nodes in `Dst` on nonempty inputs.
The 120-node chain starts at the head. The 480-node distinct-key chain
starts three nodes from the end so the first matching target is late in
the destination index. The repeated-key distribution has a third in `Src` and a single `Dst`.
All inputs and rule text are in `src/declarative/plan_probes.rs`.

## Interpretation

- **Nested `exists` (`chain`).** Wrapping one required edge in `or false`
  retains the typed scan as a semantic control. The direct conjunction can
  use a forward or reverse relation index for the outer existential. It still
  tests the inner formula in its own scope. The lookup may cross consecutive
  existential binders only. An edge under disjunction or negation is never
  required. A universal over an empty domain would also invalidate lifting.
- **Guarded `forall` (`forall`).** Compare `not edge or condition` with
  `edge implies condition`. A missing edge makes this implication true.
  Counterexamples need only be sought in the typed neighborhood. Both new
  relation optimizations leave the existing member scan for subset variables
  whose domain can be much smaller than that neighborhood.
- **Bound ID equality (`id`).** The control masks the equality with
  `COALESCE`. Two bound membership IDs cannot be null, so SQLite can see
  the equality directly and search on both type and ID. Comparisons on
  optional attributes and checked arithmetic retain their null handling.
- **Guarded top-level tuples (`pairs-*`, `coverage-*`).** Compare the
  generated tuple query and the corresponding count with an `IN` subquery
  over neighbors. This preserves set semantics even for repeated edges.
  Measure both the full domain and a typed destination subset.
- **Attribute equality (`key`, `indexed-key`).** Compare generated scalar
  lookups with an unforced join on equal text values. Repeat both with a
  secondary value index. Index construction time is printed separately.
  The join is a probe for this text field only. No forced lookup or extra
  index is part of ordinary execution.
- **Closure seeding (`seed`).** Two isolated recursive queries generate
  ordered positive-length pairs. Only intermediate nodes are excluded,
  including on reverse traversal. The experiment compares direction, without
  the production step table or closure materialization.
- **Existential reachability (`reached`).** Prepare the production closure
  once before timing. Compare a generated lookup from typed destinations
  with looking up reached IDs from a bound source and checking destination
  membership. Neither step includes the cost of building that closure.

## Selection criteria

Keep the relation and ID lookups only where the constrained domain follows
from the formula itself. No new statistics table, query cache or secondary
index is required. Re-run the matrix when changing SQLite. Names in
`EXPLAIN QUERY PLAN` can change independently of semantics.

For `chain` and `forall`, look for a search by relation and bound endpoint
on `idx_mm_rels_lookup` followed by typed membership by ID. The control
ranges over a whole type, even if only one neighbor is relevant. The
`chain` query retains a redundant edge check inside the inner formula to
preserve its scope. On a complete graph the first candidate may already
be a witness, so there can be little work left to remove. For `id`, check
that the member search uses both the type and entity ID.

Guarded pairs need separate consideration. A rule's evaluation count,
exception witnesses and ordered findings must all respect the same set
of subject tuples, even if the source repeats an edge. A query that wins
on a sparse chain can do much more work to collect every neighbor for a
single-member target set. Keep the existing tuple and count queries.

The value-index probe assumes a single text representation. More general
comparisons can include optional attributes, enum spellings and checked
expressions. Even here SQLite can use only the attribute name to start the
join despite having a value index. No generic value lookup is forced.

A selective source can favor forward traversal and a selective target can
favor reverse traversal. Looking up a witness in an already-built closure
has a different cost again. Keep the current closure strategy until the
profile of an actual rule justifies a more selective one.

## Release observations

These measurements use the changes above on `17d42d7`, Linux x86_64,
Rust 1.95.0, SQLite 3.55.0 and the locked release build with
`CARGO_PROFILE_RELEASE_LTO=false` and
`CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`. The host is shared. Times are
medians in microseconds with min–max in parentheses. VM steps are a
second measure of work independent of CPU scheduling. They are not
comparable to elapsed microseconds. All 66 pairs returned identical rows
on all seven executions, including warm-up. A second run produced the same
SQL, query plans, result sizes and VM step counts. The table selects examples
from the full matrix. A coverage query returns one row containing its
count. Degree is nominal before duplicating edges or terminating chains.

| Probe | Nodes × degree | Rows | Control µs | Experiment µs | VM steps, control → experiment |
|---|---:|---:|---:|---:|---:|
| chain | 120 × 1 | 2 | 4,590 (4,178–11,268) | 210 (192–264) | 200,654 → 4,799 |
| chain | 480 × 1 | 2 | 76,577 (73,194–107,184) | 781 (650–3,154) | 3,123,204 → 19,198 |
| chain | 80 × 40 | 0 | 10,424 (10,196–11,865) | 165 (140–269) | 441,366 → 3,211 |
| chain | 80 × 80 | 0 | 98 (94–128) | 138 (129–223) | 3,371 → 3,211 |
| forall | 120 × 1 | 0 | 4,137 (3,943–4,306) | 124 (113–161) | 233,993 → 4,954 |
| forall | 480 × 1 | 0 | 72,940 (70,975–77,038) | 502 (469–752) | 3,700,793 → 19,881 |
| forall | 80 × 80 | 0 | 4,564 (4,397–4,951) | 2,713 (2,449–3,043) | 218,571 → 154,938 |
| id | 120 × 1 | 60 | 405 (360–449) | 61 (59–69) | 50,560 → 2,350 |
| id | 480 × 1 | 240 | 8,022 (7,517–10,511) | 502 (376–683) | 785,410 → 9,370 |
| id | 80 × 80 | 40 | 212 (178–249) | 43 (40–77) | 22,910 → 1,570 |
| pairs-Node | 480 × 1 | 479 | 82,214 (80,447–83,502) | 724 (584–1,138) | 4,616,638 → 14,731 |
| pairs-Node | 80 × 80 | 6,400 | 7,359 (6,530–15,887) | 5,410 (4,882–6,136) | 217,932 → 141,429 |
| coverage-Node | 480 × 1 | 1 | 69,488 (68,997–73,417) | 411 (329–517) | 3,228,970 → 10,422 |
| coverage-Node | 80 × 80 | 1 | 2,962 (2,690–3,441) | 1,536 (1,437–1,582) | 109,133 → 83,831 |
| coverage-Dst | 480 × 1 | 1 | 31,258 (23,148–39,742) | 448 (335–786) | 1,077,613 → 9,466 |
| coverage-Dst | 80 × 80 | 1 | 58 (48–197) | 1,308 (1,196–3,961) | 1,693 → 64,951 |
| key (unique) | 480 × 1 | 240 | 39,461 (37,993–52,668) | 20,173 (18,981–20,570) | 2,517,250 → 700,809 |
| key (same) | 480 × 1 | 0 | 276 (262–381) | 256 (242–287) | 19,210 → 11,049 |
| indexed-key (unique) | 480 × 1 | 240 | 40,649 (38,692–45,182) | 51,727 (51,192–55,805) | 2,517,250 → 1,303,569 |
| indexed-key (same) | 480 × 1 | 0 | 311 (286–368) | 334 (283–583) | 19,210 → 10,569 |
| seed (unique) | 480 × 1 | 1 | 138 (107–155) | 2,796 (2,535–3,030) | 922 → 58,952 |
| seed (same) | 480 × 1 | 1 | 2,728 (2,610–2,945) | 132 (106–157) | 59,194 → 886 |
| seed (same) | 80 × 80 | 27 | 84,490 (52,060–118,635) | 1,658 (1,279–4,594) | 1,060,373 → 39,757 |
| reached (unique) | 480 × 1 | 0 | 22 (21–30) | 10 (9–14) | 825 → 25 |
| reached (same) | 480 × 1 | 159 | 166 (152–193) | 376 (355–414) | 4,800 → 9,822 |
| reached (same) | 80 × 80 | 0 | 35 (23–52) | 25 (23–32) | 524 → 576 |

The adopted plans are `chain`, `forall` and `id`. On the 480-node sparse
chain, their control queries take hundreds of thousands to millions of VM
steps. The experiments take under 20,000 each. There is a trade-off. On the
complete 80-node graph, the median for the nested existential rose from 98
to 138 µs despite a small decrease in VM steps. With 40 neighbors it fell
from 10,424 to 165 µs. A density threshold or planner hint based on one
synthetic graph would add an untested policy.

The remaining probes are experiments only. The `IN` rewrite looks promising
for two full domains. Restricting one side to a singleton reversed the result
on the complete graph. The unforced value join got slower with the extra
index on unique keys, even before its measured 1,426 µs build. For the
480-node chains, the preferred closure seed and lookup both reverse with
a change in source and destination populations. Here `unique` and `same`
refer to the whole distributions described above. Closure queries do not
test attribute equality.

These are isolated statement measurements. The results do not imply the
same change in whole-project latency, solver time or coverage cost.
