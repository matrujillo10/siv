//! ADR-005 "strict least-privilege projection": a Back-end receives only the facts its rule
//! can observe.

use siv_ir::backend::BackendInput;
use siv_runner::{InputScope, RuleSubject, build_least_privilege_input, project_binder_to_sqlite};
use siv_solver::{MergedModel, merge_l0_package};
use siv_store::{FactStore, ingest_jsonl};
use std::io::Cursor;

const SRC: &str = r#"
metamodel M {
  entity T { f: Int g: Int }
  entity U { x: Int }
  subset S of T
  relation T.link(T)
  relation T.other(T)
  relation U.peer(U)
}
metamodel Elsewhere { entity Record {} }
rule m.only_f on M {
  summary "s"
  docs "d"
  invariant { for t: T assert t.f > 0 }
}
rule m.chain on M {
  summary "s"
  docs "d"
  invariant {
    for a: T, b: T
    when a.link(b)
    assert a.f < b.f
  }
}
rule m.reach on M {
  summary "s"
  docs "d"
  invariant { for a: T, b: T forbid a.reaches(b, via: link, avoiding: S) }
}
rule m.counting on M {
  summary "s"
  docs "d"
  invariant { assert count(u: U where u.x > 3) < 10 }
}
temporal rule m.history on M {
  summary "History"
  docs "d"
  invariant {
    for old: previous.T
    assert previous.old.g >= 0 and (exists n: T where n.f > 0)
      and count(u: previous.U where previous.u.x > 0) > 0
      and sum(previous.s.f for s: previous.S) > 0
  }
}
opaque rule m.other on Elsewhere { summary "s" reason "r" docs "d" }
opaque rule m.opaque on M {
  summary "s"
  reason "r"
  docs "d"
}
"#;

struct Fixture {
    env: siv_lang::TypeEnv,
    merged: MergedModel,
}

fn fixture() -> Fixture {
    let file = siv_lang::parse_file("m.siv", SRC).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    Fixture { env, merged }
}

impl Fixture {
    fn rule(&self, name: &str) -> &siv_solver::MergedRule {
        self.merged
            .rules
            .iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("rule {name}"))
    }
}

/// Facts (as JSONL lines): `T` t1/t2/t3 with `f` and `g`, `U` u1/u2 with `x`,
/// and relations `link`, `other` (over T) and `peer` (over U).
fn facts() -> Vec<&'static str> {
    vec![
        r#"{"kind":"entity","id":"t1","type":"M.T","attrs":{"f":1,"g":10},"source_file":"a.yaml","line":1}"#,
        r#"{"kind":"entity","id":"t2","type":"M.T","attrs":{"f":2,"g":20},"source_file":"a.yaml","line":2}"#,
        r#"{"kind":"entity","id":"t3","type":"M.T","attrs":{"f":3,"g":30},"source_file":"a.yaml","line":3}"#,
        r#"{"kind":"entity","id":"u1","type":"M.U","attrs":{"x":4},"source_file":"b.yaml","line":9}"#,
        r#"{"kind":"entity","id":"u2","type":"M.U","attrs":{"x":5},"source_file":"b.yaml","line":10}"#,
        r#"{"kind":"relation","name":"M.T.link","from":"t1","to":"t2","source_file":"a.yaml","line":5}"#,
        r#"{"kind":"relation","name":"M.T.link","from":"t2","to":"t3","source_file":"a.yaml","line":6}"#,
        r#"{"kind":"relation","name":"M.T.other","from":"t3","to":"t1","source_file":"a.yaml","line":7}"#,
        r#"{"kind":"relation","name":"M.U.peer","from":"u1","to":"u2","source_file":"b.yaml","line":11}"#,
    ]
}

fn store_with(lines: &[&str], env: &siv_lang::TypeEnv) -> FactStore {
    let mut store = FactStore::open_in_memory().unwrap();
    let jsonl = lines.join("\n");
    ingest_jsonl(&mut store, Cursor::new(jsonl), "ext", "f").unwrap();
    let binder = siv_ir::ir::ResolvedBinder {
        name: "empty".into(),
        bindings: vec![],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };
    project_binder_to_sqlite(&mut store, env, &binder).unwrap();
    store
}

fn input_for(fx: &Fixture, store: &FactStore, name: &str) -> BackendInput {
    let subject = RuleSubject::opaque(&fx.env, name).unwrap();
    build_least_privilege_input(store.connection(), subject).unwrap()
}

fn ids(input: &BackendInput) -> Vec<&str> {
    input.entities.iter().map(|e| e.id.as_str()).collect()
}

fn attr_names(input: &BackendInput, id: &str) -> Vec<String> {
    input
        .entities
        .iter()
        .find(|e| e.id == id)
        .unwrap_or_else(|| panic!("entity {id}"))
        .attrs
        .keys()
        .cloned()
        .collect()
}

fn rel_names(input: &BackendInput) -> Vec<&str> {
    let mut v: Vec<&str> = input.relations.iter().map(|r| r.name.as_str()).collect();
    v.dedup();
    v
}

#[test]
fn single_field_and_count_scopes_exclude_unrelated_types_fields_and_relations() {
    let fx = fixture();
    for (rule, ty, field) in [("m.only_f", "M.T", "f"), ("m.counting", "M.U", "x")] {
        let scope = InputScope::for_rule(fx.rule(rule), &fx.env);
        assert_eq!(scope.types().iter().collect::<Vec<_>>(), [ty]);
        assert_eq!(
            scope.attrs_of(ty).unwrap().iter().collect::<Vec<_>>(),
            [field]
        );
        assert!(scope.relations().is_empty());
    }
}

#[test]
fn scope_of_a_rule_lists_exactly_its_types_attrs_and_relations() {
    let fx = fixture();
    let chain = InputScope::for_rule(fx.rule("m.chain"), &fx.env);
    assert_eq!(chain.types().iter().collect::<Vec<_>>(), ["M.T"]);
    assert_eq!(chain.relations().iter().collect::<Vec<_>>(), ["M.T.link"]);
    assert_eq!(
        chain.attrs_of("M.T").unwrap().iter().collect::<Vec<_>>(),
        ["f"]
    );

    // `avoiding: S` makes the subset's members visible (they decide which edges are followed).
    let reach = InputScope::for_rule(fx.rule("m.reach"), &fx.env);
    assert_eq!(reach.types().iter().collect::<Vec<_>>(), ["M.S", "M.T"]);
    assert_eq!(reach.relations().iter().collect::<Vec<_>>(), ["M.T.link"]);
    assert!(reach.attrs_of("M.T").is_none());
    assert!(reach.attrs_of("M.S").is_none());
}

#[test]
fn historical_reads_follow_the_same_schema_and_binding_dependencies() {
    let fx = fixture();
    let scope = InputScope::for_rule(fx.rule("m.history"), &fx.env);
    assert_eq!(
        scope.types().iter().collect::<Vec<_>>(),
        ["M.S", "M.T", "M.U"]
    );
    for (ty, attrs) in [
        ("M.T", &["f", "g"][..]),
        ("M.S", &["f"][..]),
        ("M.U", &["x"][..]),
    ] {
        assert_eq!(
            scope
                .attrs_of(ty)
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            attrs
        );
    }
}

#[test]
fn opaque_rule_gets_only_declared_facts_from_its_metamodel() {
    let fx = fixture();
    let mut lines = facts();
    lines.push(
        r#"{"kind":"entity","id":"t9","type":"M.T","attrs":{"f":9,"g":90,"undeclared":"x"},"source_file":"c.yaml","line":1}"#,
    );
    lines.push(
        r#"{"kind":"entity","id":"r1","type":"Elsewhere.Record","attrs":{},"source_file":"r.yaml","line":1}"#,
    );
    let store = store_with(&lines, &fx.env);
    let input = input_for(&fx, &store, "m.opaque");
    assert_eq!(input.rule, "m.opaque");
    assert!(input.params.is_empty());
    assert_eq!(ids(&input), ["t1", "t2", "t3", "t9", "u1", "u2"]);
    assert_eq!(input.entities[0].types, ["M.T"]);
    assert_eq!(input.entities[0].source_file, "a.yaml");
    assert_eq!(input.entities[0].line, 1);
    assert_eq!(attr_names(&input, "t9"), ["f", "g"], "declared fields only");
    assert_eq!(attr_names(&input, "u1"), ["x"]);
    assert_eq!(rel_names(&input), ["M.T.link", "M.T.other", "M.U.peer"]);
    assert_eq!(input.relations.len(), 4);
    let links: Vec<_> = input
        .relations
        .iter()
        .filter(|r| r.name == "M.T.link")
        .map(|r| (r.from.as_str(), r.to.as_str()))
        .collect();
    assert_eq!(links, [("t1", "t2"), ("t2", "t3")]);
    let other = input_for(&fx, &store, "m.other");
    assert_eq!(ids(&other), ["r1"]);
    assert!(other.relations.is_empty());
}

#[test]
fn unpopulated_opaque_metamodel_yields_no_facts() {
    let fx = fixture();
    let store = store_with(&facts(), &fx.env);
    let input = input_for(&fx, &store, "m.other");
    assert!(input.entities.is_empty() && input.relations.is_empty());
    assert_eq!(
        InputScope::for_metamodels(&[], &fx.env),
        InputScope::default()
    );
}

#[test]
fn backend_subject_rejects_declarative_and_missing_rules() {
    let fx = fixture();
    for name in ["m.only_f", "m.history", "m.missing"] {
        assert!(RuleSubject::opaque(&fx.env, name).is_err(), "{name}");
    }
}

#[test]
fn input_is_deterministic_regardless_of_fact_insertion_order() {
    let fx = fixture();
    let forward = facts();
    let mut reversed = forward.clone();
    reversed.reverse();
    let a = store_with(&forward, &fx.env);
    let b = store_with(&reversed, &fx.env);
    for name in ["m.opaque", "m.other"] {
        let ia = input_for(&fx, &a, name);
        let ib = input_for(&fx, &b, name);
        assert_eq!(
            serde_json::to_string(&ia).unwrap(),
            serde_json::to_string(&ib).unwrap(),
            "{name}"
        );
        let ids: Vec<&str> = ia.entities.iter().map(|e| e.id.as_str()).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted, "{name}: entities sorted by id");
    }
}
