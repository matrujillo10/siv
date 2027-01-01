//! Declarative back-end graph evaluation: Tarjan-based `acyclic`, seeded `reaches`, and
//! relation-driven `exists` (Milestone 3, performance). The shared semantics matrix
//! (`siv-cli/tests/semantics_matrix.rs`) pins the verdicts; these tests pin the *structure* of
//! the evaluation (no full transitive closure, cycle witnesses) and a few extra worlds.
use siv_ir::verdict::{BackendVerdict, VerdictStatus};
use siv_runner::{eval_declarative_rule, project_binder_to_sqlite};
use siv_solver::merge_l0_package;
use siv_store::{FactStore, ingest_jsonl};
use std::fmt::Write as _;
use std::io::Cursor;

const MM: &str = r#"
metamodel M {
  entity Node { name: String  w: Int }
  subset Src of Node
  subset Dst of Node
  subset Guard of Node
  relation Node.calls(Node)
}
"#;

struct Run {
    store: FactStore,
    verdict: BackendVerdict,
}

fn node(out: &mut String, ty: &str, id: &str, w: i64) {
    let _ = writeln!(
        out,
        r#"{{"kind":"entity","id":"{id}","type":"M.{ty}","attrs":{{"name":"{id}","w":{w}}},"source_file":"g","line":1}}"#
    );
}

fn edge(out: &mut String, a: &str, b: &str) {
    let _ = writeln!(
        out,
        r#"{{"kind":"relation","name":"M.Node.calls","from":"{a}","to":"{b}","source_file":"g","line":1}}"#
    );
}

fn run(invariant: &str, facts: &str) -> Run {
    let src = format!(
        "{MM}\nrule m.r on M {{\n  summary \"S\"\n  docs \"d\"\n  invariant {{ {invariant} }}\n}}\n"
    );
    let file = siv_lang::parse_file("t.siv", &src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(facts), "t", "g").unwrap();
    let binder = siv_ir::ir::ResolvedBinder {
        name: "empty".into(),
        bindings: vec![],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };
    project_binder_to_sqlite(&mut store, &env, &binder).unwrap();
    let verdict =
        eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "S").unwrap();
    Run { store, verdict }
}

fn temp_rows(run: &Run, table_prefix: &str) -> i64 {
    let conn = run.store.connection();
    let names: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_temp_master WHERE type = 'table' AND name LIKE ?1")
        .unwrap()
        .query_map([format!("{table_prefix}%")], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    names
        .iter()
        .map(|t| {
            conn.query_row(&format!("SELECT COUNT(*) FROM temp.{t}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        })
        .sum()
}

fn chain(n: usize) -> String {
    let mut f = String::new();
    for i in 0..n {
        node(&mut f, "Node", &format!("n{i:06}"), 1);
    }
    for i in 0..n - 1 {
        edge(&mut f, &format!("n{i:06}"), &format!("n{:06}", i + 1));
    }
    f
}

// --- acyclic -----------------------------------------------------------------------------------

#[test]
fn acyclic_on_a_big_chain_passes_without_building_a_closure() {
    // A closure of this chain would hold ~50M pairs; Tarjan needs none.
    let r = run("assert acyclic(calls)", &chain(10_000));
    assert_eq!(r.verdict.status, VerdictStatus::Pass);
    assert_eq!(temp_rows(&r, "mm_reach"), 0, "no transitive closure table");
}

#[test]
fn acyclic_on_a_big_ring_fails_with_a_deterministic_cycle_witness() {
    let n = 10_000;
    let mut f = chain(n);
    edge(&mut f, &format!("n{:06}", n - 1), "n000000");
    let r = run("assert acyclic(calls)", &f);
    assert_eq!(r.verdict.status, VerdictStatus::Fail);
    assert_eq!(r.verdict.findings.len(), 1);
    let msg = &r.verdict.findings[0].message;
    assert!(msg.starts_with("S (violating entity: __system__)"), "{msg}");
    let cycle = &r.verdict.findings[0].evidence.cycles[0];
    assert_eq!(cycle.nodes.len(), n + 1);
    assert_eq!(cycle.nodes.first(), cycle.nodes.last());
    assert_eq!(cycle.nodes[n - 1], "n009999");
    // The witness starts at the smallest cyclic node and (being a 10k-node ring) is elided.
    assert!(
        msg.contains("[cycle in 'M.Node.calls': n000000 -> n000001 -> n000002"),
        "{msg}"
    );
    assert!(msg.contains("-> ... -> n000000 (10000 edges)]"), "{msg}");
    assert_eq!(temp_rows(&r, "mm_reach"), 0);
    let again = run("assert acyclic(calls)", &f);
    assert_eq!(
        again.verdict.findings[0].message, *msg,
        "witness is deterministic"
    );
}

#[test]
fn global_cycles_use_the_first_locatable_witness_member_without_changing_identity() {
    use siv_runner::baseline::violation_ids;
    let mut f = String::new();
    for id in ["b", "a"] {
        node(&mut f, "Node", id, 1);
    }
    edge(&mut f, "b", "a");
    edge(&mut f, "a", "b");
    let f = f
        .replacen(
            r#""source_file":"g","line":1"#,
            r#""source_file":"b.py","line":27"#,
            1,
        )
        .replacen(
            r#""source_file":"g","line":1"#,
            r#""source_file":"a.py","line":0"#,
            1,
        );
    let result = run("assert acyclic(calls)", &f);
    let finding = &result.verdict.findings[0];
    assert_eq!((finding.source_file.as_str(), finding.line), ("b.py", 27));
    assert_eq!(finding.entity_id, "__system__");
    assert!(violation_ids(finding).is_empty());
    let cycle = &finding.evidence.cycles[0];
    assert_eq!(cycle.nodes, ["a", "b", "a"]);
    assert_eq!(cycle.relation, "M.Node.calls");

    let located = run(
        "assert acyclic(calls)",
        &f.replace(r#""line":0"#, r#""line":3"#),
    );
    let first = &located.verdict.findings[0];
    assert_eq!((first.source_file.as_str(), first.line), ("a.py", 3));
    assert_eq!(first.evidence, finding.evidence);
    assert_eq!(violation_ids(first), violation_ids(finding));

    let unknown = run(
        "assert acyclic(calls)",
        &f.replace(r#""line":27"#, r#""line":0"#),
    );
    let missing = &unknown.verdict.findings[0];
    assert_eq!((missing.source_file.as_str(), missing.line), ("", 0));
    assert_eq!(missing.evidence, finding.evidence);
}

#[test]
fn per_entity_self_reach_does_not_borrow_an_unrelated_global_cycle() {
    let mut f = String::new();
    for id in ["b", "a"] {
        node(&mut f, "Node", id, 1);
        edge(&mut f, id, id);
    }
    let result = run("for n: Node forbid n.reaches(n, via: calls)", &f);
    assert_eq!(result.verdict.findings.len(), 2);
    for finding in &result.verdict.findings {
        assert!(finding.evidence.cycles.is_empty());
        assert!(!finding.message.contains("cycle in"));
    }
}

#[test]
fn acyclic_witness_for_self_loops_and_multiple_components() {
    let mut f = String::new();
    for id in ["a", "b", "c", "d", "e", "f", "g"] {
        node(&mut f, "Node", id, 1);
    }
    // acyclic prefix a -> b; SCC {c, d, e} (c -> d -> e -> c, plus a shortcut c -> e); self-loop f.
    for (x, y) in [
        ("a", "b"),
        ("b", "c"),
        ("c", "d"),
        ("d", "e"),
        ("e", "c"),
        ("c", "e"),
        ("f", "f"),
        ("f", "g"),
    ] {
        edge(&mut f, x, y);
    }
    let r = run("assert acyclic(calls)", &f);
    assert_eq!(r.verdict.status, VerdictStatus::Fail);
    // Smallest cyclic node is `c`; its shortest cycle is c -> e -> c.
    assert!(
        r.verdict.findings[0]
            .message
            .ends_with("[cycle in 'M.Node.calls': c -> e -> c]"),
        "{}",
        r.verdict.findings[0].message
    );

    let mut only_self = String::new();
    node(&mut only_self, "Node", "x", 1);
    node(&mut only_self, "Node", "y", 1);
    edge(&mut only_self, "x", "y");
    edge(&mut only_self, "y", "y");
    let r = run("assert acyclic(calls)", &only_self);
    assert_eq!(r.verdict.status, VerdictStatus::Fail);
    assert!(
        r.verdict.findings[0]
            .message
            .ends_with("[cycle in 'M.Node.calls': y -> y]"),
        "{}",
        r.verdict.findings[0].message
    );

    let mut dag = String::new();
    for id in ["a", "b", "c", "d"] {
        node(&mut dag, "Node", id, 1);
    }
    for (x, y) in [("a", "b"), ("a", "c"), ("b", "d"), ("c", "d")] {
        edge(&mut dag, x, y);
    }
    assert_eq!(
        run("assert acyclic(calls)", &dag).verdict.status,
        VerdictStatus::Pass
    );
}

#[test]
fn a_dangling_cycle_must_not_produce_a_vacuous_acyclic_pass() {
    let mut facts = String::new();
    node(&mut facts, "Node", "a", 1);
    edge(&mut facts, "ghost1", "ghost2");
    edge(&mut facts, "ghost2", "ghost1");
    let file = siv_lang::parse_file("m.siv", MM).unwrap();
    let env = siv_lang::typecheck_files(&[file]).unwrap();
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(facts), "t", "g").unwrap();
    let binder = siv_ir::ir::ResolvedBinder {
        name: "empty".into(),
        bindings: vec![],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };
    let err = project_binder_to_sqlite(&mut store, &env, &binder).unwrap_err();
    assert!(err.to_string().contains("M.Node.calls: 4 missing"), "{err}");
}

#[test]
fn negated_and_conjoined_acyclic_keep_their_verdicts() {
    let mut cyc = String::new();
    node(&mut cyc, "Node", "a", 1);
    node(&mut cyc, "Node", "b", 1);
    edge(&mut cyc, "a", "b");
    edge(&mut cyc, "b", "a");
    assert_eq!(
        run("assert not acyclic(calls)", &cyc).verdict.status,
        VerdictStatus::Pass
    );
    let r = run("assert acyclic(calls) and count(n: Node) == 2", &cyc);
    assert_eq!(r.verdict.status, VerdictStatus::Fail);
    assert!(
        r.verdict.findings[0]
            .message
            .ends_with("[cycle in 'M.Node.calls': a -> b -> a]")
    );
    // Not a top-level `acyclic` conjunct: no witness is attached (it could be misleading).
    let r = run("assert acyclic(calls) or count(n: Node) == 5", &cyc);
    assert_eq!(r.verdict.status, VerdictStatus::Fail);
    assert!(!r.verdict.findings[0].message.contains("cycle in"));
    let r = run("for n: Node assert not n.reaches(n, via: calls)", &cyc);
    assert_eq!(r.verdict.status, VerdictStatus::Fail);
    assert_eq!(r.verdict.findings.len(), 2);
}

// --- reaches -----------------------------------------------------------------------------------

#[test]
fn reaches_closure_is_seeded_only_from_the_source_type() {
    // 1000-node chain: Src = the last two nodes, Dst = the very last. A full closure would hold
    // ~500k pairs; seeded from `Src` it holds exactly 1 + 1 pairs (n998 -> n999, n999 -> nothing).
    let n = 1000;
    let mut f = String::new();
    for i in 0..n {
        let ty = match i {
            998 => "Src",
            999 => "Dst",
            _ => "Node",
        };
        node(&mut f, ty, &format!("n{i:04}"), 1);
    }
    for i in 0..n - 1 {
        edge(&mut f, &format!("n{i:04}"), &format!("n{:04}", i + 1));
    }
    let r = run("for a: Src, b: Dst forbid a.reaches(b, via: calls)", &f);
    assert_eq!(r.verdict.status, VerdictStatus::Fail);
    assert_eq!(temp_rows(&r, "mm_reach"), 1);
}

#[test]
fn reaches_from_a_front_chain_source_still_finds_the_far_target() {
    let n = 2000;
    let mut f = String::new();
    for i in 0..n {
        let ty = match i {
            0 => "Src",
            1999 => "Dst",
            _ => "Node",
        };
        node(&mut f, ty, &format!("n{i:04}"), 1);
    }
    for i in 0..n - 1 {
        edge(&mut f, &format!("n{i:04}"), &format!("n{:04}", i + 1));
    }
    let r = run("for a: Src, b: Dst forbid a.reaches(b, via: calls)", &f);
    assert_eq!(r.verdict.status, VerdictStatus::Fail);
    assert_eq!(temp_rows(&r, "mm_reach"), 1999, "only Src's own closure");
    // Cut the chain: no longer reachable.
    let cut = f.replace(
        r#"{"kind":"relation","name":"M.Node.calls","from":"n1000","to":"n1001","source_file":"g","line":1}"#,
        "",
    );
    assert_eq!(
        run("for a: Src, b: Dst forbid a.reaches(b, via: calls)", &cut)
            .verdict
            .status,
        VerdictStatus::Pass
    );
}

#[test]
fn reaches_terminates_on_cycles_and_respects_avoiding() {
    let mut f = String::new();
    node(&mut f, "Src", "s", 1);
    node(&mut f, "Guard", "g", 1);
    node(&mut f, "Node", "m", 1);
    node(&mut f, "Dst", "t", 1);
    // s -> m -> s (cycle), m -> g -> t (only path to t goes through the guard), t -> t.
    for (x, y) in [("s", "m"), ("m", "s"), ("m", "g"), ("g", "t"), ("t", "t")] {
        edge(&mut f, x, y);
    }
    assert_eq!(
        run("for a: Src, b: Dst forbid a.reaches(b, via: calls)", &f)
            .verdict
            .status,
        VerdictStatus::Fail
    );
    assert_eq!(
        run(
            "for a: Src, b: Dst forbid a.reaches(b, via: calls, avoiding: Guard)",
            &f
        )
        .verdict
        .status,
        VerdictStatus::Pass
    );
    // A source in the avoided set may take its first step; a reached guard cannot be left.
    assert_eq!(
        run(
            "for a: Guard, b: Dst forbid a.reaches(b, via: calls, avoiding: Guard)",
            &f
        )
        .verdict
        .status,
        VerdictStatus::Fail
    );
}

// --- exists driven by the relation ---------------------------------------------------------------

fn star(n: usize) -> String {
    // Hub `h` calls n leaves; leaf `l{i}` has weight i. Plus many unrelated nodes.
    let mut f = String::new();
    node(&mut f, "Src", "h", 0);
    for i in 0..n {
        node(&mut f, "Node", &format!("l{i}"), i as i64);
        edge(&mut f, "h", &format!("l{i}"));
    }
    for i in 0..n {
        node(&mut f, "Node", &format!("u{i}"), 100);
    }
    f
}

#[test]
fn exists_driven_by_the_relation_matches_the_member_scan_semantics() {
    let f = star(50);
    // Forward: hub calls some leaf with w > 40 (yes), w > 60 (no: unrelated nodes have w=100 but
    // are not called).
    for (inv, expect) in [
        (
            "for a: Src assert exists b: Node where (a.calls(b) and b.w > 40)",
            VerdictStatus::Pass,
        ),
        (
            "for a: Src assert exists b: Node where (a.calls(b) and b.w > 60)",
            VerdictStatus::Fail,
        ),
        (
            "for a: Src assert exists b: Node where a.calls(b)",
            VerdictStatus::Pass,
        ),
        // Order of the conjuncts is irrelevant.
        (
            "for a: Src assert exists b: Node where (b.w > 40 and a.calls(b))",
            VerdictStatus::Pass,
        ),
        // Reverse direction: nobody is called by a leaf.
        (
            "for a: Src assert exists b: Node where b.calls(a)",
            VerdictStatus::Fail,
        ),
        (
            "for a: Src assert not exists b: Node where b.calls(a)",
            VerdictStatus::Pass,
        ),
        // The type of the quantified variable still restricts the relation target.
        (
            "for a: Src assert exists b: Dst where a.calls(b)",
            VerdictStatus::Fail,
        ),
        // Negated / nested.
        (
            "for a: Src assert not exists b: Node where (a.calls(b) and b.w > 60)",
            VerdictStatus::Pass,
        ),
        (
            "for a: Src assert exists b: Node where (a.calls(b) and exists c: Node where b.calls(c))",
            VerdictStatus::Fail,
        ),
        // `exists` over a relation atom alone, and a relation atom under `or` (not driven).
        (
            "for a: Src assert exists b: Node where (a.calls(b) or b.w > 99)",
            VerdictStatus::Pass,
        ),
    ] {
        let r = run(inv, &f);
        assert_eq!(r.verdict.status, expect, "{inv}");
    }
}

#[test]
fn rels_indexes_serve_both_directions_of_a_relation_driven_join() {
    let f = star(2_000);
    let r = run("for a: Src assert exists b: Node where a.calls(b)", &f);
    assert_eq!(r.verdict.status, VerdictStatus::Pass);
    let conn = r.store.connection();
    let plan = |sql: &str| -> String {
        conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .map(|d| d.unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    };
    // Same join shape the declarative back-end emits for `a.calls(b)` / `b.calls(a)`.
    let fwd = plan(
        "SELECT 1 FROM mm_rels r CROSS JOIN mm_members m \
         ON m.canonical_type = 'M.Node' AND m.entity_id = r.to_id \
         WHERE r.canonical_rel = 'M.Node.calls' AND r.from_id = 'h'",
    );
    assert!(
        fwd.contains("idx_mm_rels_lookup") && !fwd.contains("SCAN r"),
        "{fwd}"
    );
    let rev = plan(
        "SELECT 1 FROM mm_rels r CROSS JOIN mm_members m \
         ON m.canonical_type = 'M.Node' AND m.entity_id = r.from_id \
         WHERE r.canonical_rel = 'M.Node.calls' AND r.to_id = 'l7'",
    );
    assert!(
        rev.contains("idx_mm_rels_rev") && !rev.contains("SCAN r"),
        "{rev}"
    );
}

#[test]
fn global_comparisons_explain_the_decisive_values_only() {
    let mut f = String::new();
    node(&mut f, "Node", "a", 17);
    node(&mut f, "Node", "b", 25);
    for (rule, op, expected) in [
        ("assert sum(n.w for n: Node) <= 40", "<=", true),
        ("forbid sum(n.w for n: Node) > 40", ">", false),
    ] {
        let v = run(rule, &f).verdict;
        assert_eq!(v.status, VerdictStatus::Fail);
        let finding = &v.findings[0];
        assert!(
            finding
                .message
                .contains(&format!("observed 42 {op} 40, expected {expected}"))
        );
        assert_eq!(finding.entity_id, "__system__");
        assert!(finding.tuple.is_empty());
        let j = serde_json::to_value(finding).unwrap();
        assert_eq!(
            j["evidence"]["comparison"],
            serde_json::json!({
                "left": 42, "operator": op, "right": 40, "expected": expected,
            })
        );
    }
    let v = run("assert count(n: Node) == 2 and count(n: Node) == 3", &f).verdict;
    assert_eq!(v.status, VerdictStatus::Fail);
    assert!(v.findings[0].evidence.is_empty());
    let v = run("assert 1 > count(n: Node)", &f).verdict;
    assert_eq!(v.findings[0].evidence.comparison.as_ref().unwrap().right, 2);
}

#[test]
fn nested_existence_and_edge_guards_preserve_domains_and_indeterminate_values() {
    let mut f = String::new();
    node(&mut f, "Src", "a", 0);
    node(&mut f, "Node", "b", 1);
    node(&mut f, "Dst", "c", 1);
    node(&mut f, "Node", "d", i64::MAX);
    edge(&mut f, "a", "b");
    edge(&mut f, "b", "c");

    use VerdictStatus::{Error, Fail, Pass};
    let chain = "for a: Src assert exists b: Node, c: Dst where (a.calls(b) and b.calls(c))";
    let all = "for a: Src assert forall b: Node where (a.calls(b) implies b.w + 1 > 0)";
    for (inv, status) in [
        (chain, Pass),
        // The inner a shadows the outer one. It cannot constrain b to
        // predecessors of the source, which has no incoming edge.
        (
            "for a: Src assert exists b: Node where exists a: Dst where b.calls(a)",
            Pass,
        ),
        (
            "for c: Dst assert exists b: Node, a: Src where (b.calls(c) and a.calls(b))",
            Pass,
        ),
        (
            "for a: Src assert exists b: Node, c: Guard where (a.calls(b) and c.w > 0)",
            Fail,
        ),
        (
            "for a: Src assert exists b: Node, c: Dst where (a.calls(b) and c.calls(b))",
            Fail,
        ),
        (
            "for c: Dst assert exists b: Node, a: Src where (c.calls(b) or a.w == 0)",
            Pass,
        ),
        (all, Pass), // The overflowing d is not adjacent to a.
        (
            "for c: Dst assert forall b: Node where (b.calls(c) implies b.w == 0)",
            Fail,
        ),
        (
            "for c: Dst assert forall b: Node where (c.calls(b) implies false)",
            Pass,
        ),
        (
            "for c: Dst assert forall b: Src where (b.calls(c) implies false)",
            Pass,
        ),
    ] {
        assert_eq!(run(inv, &f).verdict.status, status, "{inv}");
    }

    edge(&mut f, "a", "d");
    assert_eq!(run(all, &f).verdict.status, Error);
    // An overflow cannot hide a separate counterexample or a valid witness.
    assert_eq!(
        run(
            "for a: Src assert forall b: Node where (a.calls(b) implies b.w + 1 == 0)",
            &f
        )
        .verdict
        .status,
        Fail
    );
    assert_eq!(
        run(
            "for a: Src assert exists b: Node, c: Dst where (a.calls(b) and b.w + 1 > c.w)",
            &f
        )
        .verdict
        .status,
        Pass
    );
}

#[test]
fn existential_identity_keeps_subset_membership_and_finding_order() {
    let mut f = String::new();
    node(&mut f, "Node", "z", 0);
    node(&mut f, "Src", "s", 0);
    node(&mut f, "Dst", "a", 0);
    let r = run("for a: Node assert exists b: Src where b == a", &f);
    assert_eq!(r.verdict.entities_evaluated, Some(3));
    let ids: Vec<_> = r
        .verdict
        .findings
        .iter()
        .map(|f| f.entity_id.as_str())
        .collect();
    assert_eq!(ids, ["a", "z"]);
}
