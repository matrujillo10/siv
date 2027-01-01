//! Declarative back-end performance benchmark (`harness = false`, `std::time` only).
//!
//! Evaluates the three graph-heavy rule shapes the declarative back-end lowers specially
//! (`reaches`, `acyclic`, relation-driven `exists`) over synthetic 10k-node graphs (chain,
//! random graph with a fixed seed, ring) and prints one timing line per case.
//!
//! ```text
//! cargo bench -p siv-runner --bench declarative_perf              # N = 10000
//! SIV_BENCH_N=2000 cargo bench -p siv-runner --bench declarative_perf
//! cargo bench -p siv-runner --bench declarative_perf -- reaches   # only cases whose name contains `reaches`
//! ```
//!
//! Timings cover `eval_declarative_rule` only (the SQL lowering, the temp tables it builds and
//! the queries); fact ingestion and projection are excluded. Each case is run `SIV_BENCH_REPS`
//! times (default 3) on a fresh projection and the best time is reported.
use siv_ir::verdict::VerdictStatus;
use siv_runner::{eval_declarative_rule, project_binder_to_sqlite};
use siv_solver::merge_l0_package;
use siv_store::{FactStore, ingest_jsonl};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Cursor;
use std::time::Instant;

const SRC: &str = r#"
metamodel B {
  entity Node { name: String  w: Int }
  subset Src of Node
  subset Dst of Node
  subset Probe of Node
  relation Node.calls(Node)
}
rule b.reaches on B {
  summary "Src must not reach Dst"
  docs "d.md"
  invariant { for a: Src, b: Dst forbid a.reaches(b, via: calls) }
}
rule b.reaches_avoiding on B {
  summary "Src must not reach Dst avoiding Probe"
  docs "d.md"
  invariant { for a: Src, b: Dst forbid a.reaches(b, via: calls, avoiding: Probe) }
}
rule b.acyclic on B {
  summary "No call cycles"
  docs "d.md"
  invariant { assert acyclic(calls) }
}
rule b.exists on B {
  summary "Every probe calls a heavy node"
  docs "d.md"
  invariant { for a: Probe assert exists b: Node where (a.calls(b) and b.w > 5) }
}
"#;

#[derive(Clone, Copy)]
enum Shape {
    Chain,
    Random,
    Ring,
}

impl Shape {
    fn name(self) -> &'static str {
        match self {
            Shape::Chain => "chain",
            Shape::Random => "random",
            Shape::Ring => "ring",
        }
    }
}

/// Deterministic xorshift64* so the "random" graph is identical on every run and machine.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// Node `i`'s fact type: the first 10 nodes are `Src`, the last 10 `Dst`, every tenth (offset 5)
/// is a `Probe`; the rest are plain `Node`s.
fn node_type(i: usize, n: usize) -> &'static str {
    if i < 10 {
        "B.Src"
    } else if i >= n - 10 {
        "B.Dst"
    } else if i % 10 == 5 {
        "B.Probe"
    } else {
        "B.Node"
    }
}

fn facts(shape: Shape, n: usize) -> String {
    let mut out = String::new();
    for i in 0..n {
        let _ = writeln!(
            out,
            r#"{{"kind":"entity","id":"n{i}","type":"{}","attrs":{{"name":"n{i}","w":{}}},"source_file":"g","line":1}}"#,
            node_type(i, n),
            i % 11
        );
    }
    let mut edges: Vec<(usize, usize)> = Vec::new();
    match shape {
        Shape::Chain => edges.extend((0..n - 1).map(|i| (i, i + 1))),
        Shape::Ring => edges.extend((0..n).map(|i| (i, (i + 1) % n))),
        Shape::Random => {
            let mut rng = Rng(0x5eed_1234_abcd_ef01);
            let mut seen = HashSet::new();
            for i in 0..n {
                for _ in 0..2 {
                    let j = (rng.next() % n as u64) as usize;
                    if seen.insert((i, j)) {
                        edges.push((i, j));
                    }
                }
            }
        }
    }
    for (a, b) in edges {
        let _ = writeln!(
            out,
            r#"{{"kind":"relation","name":"B.Node.calls","from":"n{a}","to":"n{b}","source_file":"g","line":1}}"#
        );
    }
    out
}

fn main() {
    // `cargo bench` passes `--bench`; any other non-flag argument is a name filter.
    let filter: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let n: usize = std::env::var("SIV_BENCH_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    let reps: usize = std::env::var("SIV_BENCH_REPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    assert!(n >= 40, "SIV_BENCH_N must be at least 40");

    let file = siv_lang::parse_file("bench.siv", SRC).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    let binder = siv_ir::ir::ResolvedBinder {
        name: "empty".into(),
        bindings: vec![],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };

    println!("declarative_perf: n = {n}, best of {reps}");
    println!(
        "{:<8} {:<18} {:>10} {:>8}",
        "graph", "rule", "ms", "verdict"
    );
    for shape in [Shape::Chain, Shape::Random, Shape::Ring] {
        let jsonl = facts(shape, n);
        for rule in &merged.rules {
            let case = format!("{}/{}", shape.name(), rule.name);
            if !filter.is_empty() && !filter.iter().any(|f| case.contains(f.as_str())) {
                continue;
            }
            let mut best = f64::MAX;
            let mut status = VerdictStatus::Pass;
            for _ in 0..reps {
                let mut store = FactStore::open_in_memory().unwrap();
                ingest_jsonl(&mut store, Cursor::new(jsonl.as_str()), "bench", "g").unwrap();
                project_binder_to_sqlite(&mut store, &env, &binder).unwrap();
                let t = Instant::now();
                let v = eval_declarative_rule(store.connection(), &merged, rule, "s").unwrap();
                best = best.min(t.elapsed().as_secs_f64() * 1000.0);
                status = v.status;
            }
            println!(
                "{:<8} {:<18} {:>10.1} {:>8}",
                shape.name(),
                rule.name,
                best,
                format!("{status:?}")
            );
        }
    }
}
