//! Opt-in SQL experiments. See `benches/sql_plans.md` for controls and limitations.
use super::*;
use crate::project_binder_to_sqlite;
use rusqlite::{StatementStatus, types::Value};
use serde_json::json;
use siv_store::FactStore;
use std::time::Instant;

// Create the actual projected schema. Populate at the projection boundary to
// isolate each SQL hypothesis from ingestion, extractor and binder timings.
fn graph(n: usize, fanout: usize, repeated: bool) -> FactStore {
    let mut store = FactStore::open_in_memory().unwrap();
    let binder = siv_ir::ir::ResolvedBinder {
        name: "empty".into(),
        bindings: vec![],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };
    project_binder_to_sqlite(&mut store, &compile("assert true").env, &binder).unwrap();
    let tx = store.connection_mut().transaction().unwrap();
    for i in 0..n {
        let id = format!("node-{i:05}");
        tx.execute(
            "INSERT INTO mm_entities VALUES (?1,'model.rs',?2)",
            (&id, i as i64 + 1),
        )
        .unwrap();
        for (ty, included) in [
            ("M.Node", true),
            ("M.Choice", i.is_multiple_of(2)),
            ("M.Stop", i.is_multiple_of(17)),
            (
                "M.Src",
                if repeated {
                    i.is_multiple_of(3)
                } else {
                    // The small chain reaches its first candidate immediately.
                    // The larger one reaches only the final typed candidate.
                    i == if n > 120 { n - 3 } else { 0 }
                },
            ),
            ("M.Dst", if repeated { i == 1 } else { i % 3 == 1 }),
        ] {
            if included {
                tx.execute("INSERT INTO mm_members VALUES (?1,?2)", (ty, &id))
                    .unwrap();
            }
        }
        tx.execute(
            "INSERT INTO mm_attrs VALUES (?1,'key',?2,NULL,NULL)",
            (&id, if repeated { "same" } else { &id }),
        )
        .unwrap();
        for j in 1..=fanout {
            // A sparse chain or a cyclic graph. The duplicate edges are
            // intentional: joins on raw mm_rels must preserve set semantics.
            if fanout == 1 && i + j >= n {
                continue;
            }
            let dst = format!("node-{:05}", (i + j) % n);
            for _ in 0..=usize::from(j == 1 && i.is_multiple_of(7)) {
                tx.execute(
                    "INSERT INTO mm_rels VALUES ('M.Node.calls',?1,?2)",
                    (&id, &dst),
                )
                .unwrap();
            }
        }
    }
    tx.commit().unwrap();
    store
}

fn compile(invariant: &str) -> MergedModel {
    let source = format!(
        r#"
metamodel M {{
  entity Node {{ key: String }}
  subset Src of Node
  subset Dst of Node
  subset Choice of Node
  subset Stop of Node
  relation Node.calls(Node)
}}
rule m.probe on M {{
  summary "SQL probe"
  docs "sample.md"
  invariant {{ {invariant} }}
}}"#
    );
    let file = siv_lang::parse_file("probe.siv", &source).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    siv_solver::merge_l0_package(&env, &[file]).unwrap()
}

fn lowered(conn: &Connection, invariant: &str) -> String {
    let model = compile(invariant);
    let mut ctx = SqlCtx::new(&model, "", "");
    let sql = ctx.build_violation_query(&model.rules[0]).unwrap();
    ctx.prepare(conn).unwrap();
    sql
}

fn coverage(conn: &Connection, invariant: &str) -> String {
    let model = compile(invariant);
    let mut ctx = SqlCtx::new(&model, "", "");
    let (_, sql) = ctx.build_coverage_query(&model.rules[0]).unwrap();
    ctx.prepare(conn).unwrap();
    sql.unwrap()
}

fn rows(conn: &Connection, sql: &str) -> (Vec<Vec<Value>>, i32) {
    let mut stmt = conn.prepare(sql).unwrap();
    let n = stmt.column_count();
    let values = stmt
        .query_map([], |row| {
            (0..n)
                .map(|i| row.get(i))
                .collect::<rusqlite::Result<Vec<Value>>>()
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    (values, stmt.get_status(StatementStatus::VmStep))
}

// Both alternatives return every ordered row including source hints, not
// merely a count. Take plans outside timed statements. Alternate who starts.
fn compare(conn: &Connection, case: &str, left: &str, right: &str) {
    let queries = [left, right];
    let mut times = [Vec::new(), Vec::new()];
    let (expected, _) = rows(conn, left);
    let (candidate, _) = rows(conn, right);
    assert_eq!(expected, candidate, "{case}");
    let mut steps = [0; 2];
    for rep in 0..6 {
        for i in [rep % 2, 1 - rep % 2] {
            let start = Instant::now();
            let (output, vm) = rows(conn, queries[i]);
            times[i].push(start.elapsed().as_micros());
            assert_eq!(expected, output, "{case}");
            steps[i] = vm;
        }
    }
    for i in 0..2 {
        let plan = rows(conn, &format!("EXPLAIN QUERY PLAN {}", queries[i]))
            .0
            .into_iter()
            .map(|row| match &row[3] {
                Value::Text(detail) => detail.clone(),
                other => panic!("unexpected plan: {other:?}"),
            })
            .collect::<Vec<_>>();
        println!(
            "{}",
            json!({"case":case,"alternative":i,"rows":expected.len(),"vm_steps":steps[i],
            "samples_us":times[i],"sql":queries[i],"plan":plan})
        );
    }
}

#[test]
#[ignore = "release SQL experiment; use --ignored --nocapture"]
fn sql_plan_experiments() {
    for (n, fanout, repeated) in [
        (0, 1, false),
        (120, 1, false),
        (480, 1, false),
        (480, 1, true),
        (80, 40, true),
        (80, 80, true),
    ] {
        println!(
            "{}",
            json!({"sqlite":rusqlite::version(),"nodes":n,"fanout":fanout,"repeated":repeated})
        );
        let store = graph(n, fanout, repeated);
        let conn = store.connection();
        let sql = |rule: &str| lowered(conn, rule);
        compare(
            conn,
            "chain",
            &sql(
                "for a: Node assert exists b: Node, c: Node where ((a.calls(b) or false) and b.calls(c))",
            ),
            &sql("for a: Node assert exists b: Node, c: Node where (a.calls(b) and b.calls(c))"),
        );
        compare(
            conn,
            "forall",
            &sql(
                "for a: Node assert forall b: Node where (not a.calls(b) or b.key != \"blocked\")",
            ),
            &sql(
                "for a: Node assert forall b: Node where (a.calls(b) implies b.key != \"blocked\")",
            ),
        );
        // A raw join would overcount duplicates. Compare both full ordered
        // tuples and guard coverage, including a small target subset.
        for ty in ["Node", "Dst"] {
            let invariant = format!("for a: Node, b: {ty} when a.calls(b) assert false");
            let from = "FROM mm_members a CROSS JOIN mm_members b";
            let filter = format!(
                "WHERE a.canonical_type='M.Node' AND b.canonical_type='M.{ty}'
                 AND b.entity_id IN (SELECT to_id FROM mm_rels
                     WHERE canonical_rel='M.Node.calls' AND from_id=a.entity_id)"
            );
            compare(
                conn,
                &format!("pairs-{ty}"),
                &sql(&invariant),
                &format!(
                    "SELECT a.entity_id,b.entity_id,e.source_file,e.line
                    {from} LEFT JOIN mm_entities e ON e.id=a.entity_id
                    {filter} ORDER BY 1,2"
                ),
            );
            compare(
                conn,
                &format!("coverage-{ty}"),
                &coverage(conn, &invariant),
                &format!("SELECT COUNT(*) {from} {filter}"),
            );
        }
        compare(
            conn,
            "id",
            "SELECT a.entity_id,e.source_file,e.line FROM mm_members a
             LEFT JOIN mm_entities e ON e.id=a.entity_id WHERE a.canonical_type='M.Node'
             AND NOT EXISTS (SELECT 1 FROM mm_members b WHERE b.canonical_type='M.Choice'
             AND COALESCE(b.entity_id=a.entity_id,0)!=0) ORDER BY 1",
            &sql("for a: Node assert exists b: Choice where b == a"),
        );

        let attr = sql("for a: Node assert exists b: Choice where b.key == a.key");
        let join = "SELECT a.entity_id,e.source_file,e.line FROM mm_members a
            JOIN mm_entities e ON e.id=a.entity_id WHERE a.canonical_type='M.Node' AND NOT EXISTS (
                SELECT 1 FROM mm_attrs x
                JOIN mm_attrs y ON y.attr_name='key' AND y.val_text=x.val_text
                JOIN mm_members b ON b.canonical_type='M.Choice' AND b.entity_id=y.entity_id
                WHERE x.entity_id=a.entity_id AND x.attr_name='key') ORDER BY 1";
        compare(conn, "key", &attr, join);
        let start = Instant::now();
        conn.execute_batch("CREATE INDEX temp.by_value ON mm_attrs(attr_name,val_text,entity_id)")
            .unwrap();
        println!(
            "{}",
            json!({"build_value_index_us":start.elapsed().as_micros()})
        );
        compare(conn, "indexed-key", &attr, join);
        conn.execute_batch("DROP INDEX temp.by_value").unwrap();

        // Filtering only intermediates works in both directions. Both sides
        // seed a positive-length path at the chosen end and return (src,dst).
        compare(conn, "seed",
            "WITH RECURSIVE p(src,dst) AS (
                SELECT from_id,to_id FROM mm_members m CROSS JOIN mm_rels e ON m.entity_id=e.from_id
                 WHERE m.canonical_type='M.Src' AND e.canonical_rel='M.Node.calls'
                UNION
                SELECT src,to_id FROM p CROSS JOIN mm_rels e ON e.from_id=dst
                 WHERE e.canonical_rel='M.Node.calls' AND NOT EXISTS (
                    SELECT 1 FROM mm_members WHERE canonical_type='M.Stop' AND entity_id=dst))
             SELECT src,dst FROM p JOIN mm_members d ON d.entity_id=dst AND d.canonical_type='M.Dst' ORDER BY 1,2",
            "WITH RECURSIVE p(src,dst) AS (
                SELECT from_id,to_id FROM mm_members m CROSS JOIN mm_rels e ON m.entity_id=e.to_id
                 WHERE m.canonical_type='M.Dst' AND e.canonical_rel='M.Node.calls'
                UNION
                SELECT from_id,dst FROM p CROSS JOIN mm_rels e ON e.to_id=src
                 WHERE e.canonical_rel='M.Node.calls' AND NOT EXISTS (
                    SELECT 1 FROM mm_members WHERE canonical_type='M.Stop' AND entity_id=src))
             SELECT src,dst FROM p JOIN mm_members s ON s.entity_id=src AND s.canonical_type='M.Src' ORDER BY 1,2");

        // The closure is identical and prepared just once outside this comparison.
        compare(conn, "reached",
            &sql("for a: Src assert exists b: Dst where a.reaches(b, via: calls, avoiding: Stop)"),
            "SELECT a.entity_id,e.source_file,e.line FROM mm_members a
             JOIN mm_entities e ON e.id=a.entity_id WHERE a.canonical_type='M.Src' AND NOT EXISTS (
                SELECT 1 FROM mm_reach_0 p CROSS JOIN mm_members b
                  ON b.canonical_type='M.Dst' AND b.entity_id=p.dst WHERE p.src=a.entity_id) ORDER BY 1");
    }
}
