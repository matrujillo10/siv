use siv_ir::ast::{Declaration, Literal};
use siv_ir::ir::CoreFormula;
use siv_lang::{lower_rule, parse_file, typecheck_files};
use std::collections::HashMap;

#[test]
fn parses_and_typechecks_full_spec_examples() {
    let src = r#"
metamodel DataModel {
  enum DeletePolicy { Soft, Physical }

  entity Table {
    name: String
    schema: String
    delete_policy: DeletePolicy
  }

  entity Column {
    name: String
    indexed: Bool
  }

  entity Operation {
    name: String
  }

  subset TenantScoped of Table
  subset DataRecord of Table

  relation Table.has(Column)
  relation Operation.deletes(DataRecord)
}

metamodel ServiceBoundary {
  entity Worker { timeout_ms: Int }
  entity Gateway { timeout_ms: Int }
  entity Ingress { timeout_ms: Int }

  relation Gateway.fronts(Worker)
  relation Ingress.exposes(Gateway)
}

metamodel MigrationGraph {
  entity Migration { name: String }
  relation Migration.parents(Migration)
}

metamodel SystemGraph {
  entity Node { name: String }
  subset PublicEndpoint of Node
  subset PiiStorage of Node
  subset AuthGuard of Node
  relation Node.calls(Node)
}

rule multi_tenant.require_column(column_name: String = "tenant_id") on DataModel {
  summary "Every tenant-scoped table must have the tenant identifier column"
  docs "./rules/require_column.md"

  invariant {
    for table: TenantScoped
    assert exists col: Column where (table.has(col) and col.name == column_name)
  }
}

rule multi_tenant.no_physical_delete on DataModel {
  summary "Data records must never be physically deleted"
  docs "./rules/no_physical_delete.md"

  invariant {
    for op: Operation, rec: DataRecord
    forbid op.deletes(rec)
  }
}

rule timeout_chain.ordered on ServiceBoundary {
  summary "Timeouts must strictly increase from worker to gateway to ingress"
  docs "./rules/timeout_chain.md"

  invariant {
    for worker: Worker, gateway: Gateway, ingress: Ingress
    when gateway.fronts(worker) and ingress.exposes(gateway)
    assert worker.timeout_ms < gateway.timeout_ms < ingress.timeout_ms
  }
}

rule security.no_unauthenticated_pii on SystemGraph {
  summary "No public endpoint may reach PII storage without passing through an auth guard"
  docs "./rules/no_unauthenticated_pii.md"

  invariant {
    for ep: PublicEndpoint, store: PiiStorage
    forbid ep.reaches(store, via: calls, avoiding: AuthGuard)
  }
}

predicate is_head(m: Migration) =
  not exists child: Migration where child.parents(m)

rule schema.single_migration_head on MigrationGraph {
  summary "Migration history must have exactly one head"
  docs "./rules/single_migration_head.md"

  invariant {
    assert count(m: Migration where is_head(m)) == 1
  }
}

opaque rule quality.no_copy_paste on SystemGraph {
  summary "No duplicated code blocks exceeding 30 tokens"
  reason "Token similarity heuristics fall outside decidable L0/L1 logic"
  docs "./rules/no_copy_paste.md"
}

ruleset acme {
  use multi_tenant.require_column(column_name: "org_id")
  use multi_tenant.no_physical_delete
  use timeout_chain.ordered
}

binder acme {
  import preset "postgres-multi-tenant@1.2"
  override postgres_multi_tenant.default_tables {
    exclude where name in ["global_currencies", "country_codes"]
    because "Shared reference catalogs"
  }
  bind invoice_pdfs: storage.BucketObject where prefix == "invoices/"
    as DataModel.DataRecord
  unclassified postgres.Table => fail
}

exceptions acme {
  except multi_tenant.no_physical_delete
    for storage.BucketObject where prefix == "invoices/"
    when delete_policy == DeletePolicy.Soft
    because "Required by retention policy"
}

scenario invalid_timeout_chain on ServiceBoundary expect fail {
  Worker w { timeout_ms: 5000 }
  Gateway g { timeout_ms: 3000 }
  Ingress i { timeout_ms: 10000 }
  g.fronts(w)
  i.exposes(g)
}
"#;

    let file = parse_file("spec.siv", src).expect("spec should parse");
    let env = typecheck_files(std::slice::from_ref(&file)).expect("spec should typecheck");

    // Verify lowering of parameterized rule + chained comparison + predicate inlining
    let require_col = file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) if r.name.as_dotted() == "multi_tenant.require_column" => Some(r),
            _ => None,
        })
        .unwrap();
    let mut overrides = HashMap::new();
    overrides.insert("column_name".into(), Literal::String("org_id".into()));
    let lowered = lower_rule(&env, require_col, &overrides)
        .expect("lowering should succeed")
        .formula();
    assert!(matches!(lowered, CoreFormula::Forall { .. }));

    let timeout_rule = file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) if r.name.as_dotted() == "timeout_chain.ordered" => Some(r),
            _ => None,
        })
        .unwrap();
    let lowered_timeout = lower_rule(&env, timeout_rule, &HashMap::new())
        .unwrap()
        .formula();
    let json = serde_json::to_string(&lowered_timeout).unwrap();
    assert!(json.contains("\"Lt\""));
}

#[test]
fn rejects_nonlinear_multiplication_at_parse_time() {
    let src = r#"
metamodel M { entity X { a: Int b: Int } }
rule r on M {
  summary "bad"
  docs "bad.md"
  invariant {
    for x: X
    assert x.a * x.b > 0
  }
}
"#;
    let err = parse_file("bad.siv", src).unwrap_err();
    assert!(err.to_string().contains("nonlinear multiplication"));
}

#[test]
fn rejects_recursive_predicate() {
    let src = r#"
metamodel M { entity N { name: String } }
predicate p(x: N) = q(x)
predicate q(x: N) = p(x)
"#;
    let file = parse_file("rec.siv", src).unwrap();
    let err = typecheck_files(&[file]).unwrap_err();
    assert!(err.to_string().contains("recursive predicate"));
}

#[test]
fn rejects_enum_compared_with_string() {
    let src = r#"
metamodel M {
  enum State { Active, Archived }
  entity Item { state: State }
}
rule r on M {
  summary "bad enum cmp"
  docs "d.md"
  invariant {
    for i: Item
    assert i.state == "Active"
  }
}
"#;
    let file = parse_file("enum_cmp.siv", src).unwrap();
    let err = typecheck_files(&[file]).unwrap_err();
    assert!(err.to_string().contains("cannot compare"));
}

#[test]
fn rejects_reversed_relation_receiver() {
    let src = r#"
metamodel M {
  entity Worker { timeout_ms: Int }
  entity Gateway { timeout_ms: Int }
  relation Gateway.fronts(Worker)
}
rule r on M {
  summary "reversed"
  docs "d.md"
  invariant {
    for w: Worker, g: Gateway
    assert w.fronts(g)
  }
}
"#;
    let file = parse_file("rev.siv", src).unwrap();
    let err = typecheck_files(&[file]).unwrap_err();
    assert!(err.to_string().contains("no relation 'fronts'"));
}

#[test]
fn lexer_reports_utf8_character_cleanly() {
    let src = "// comentario con ñ y tildes\nmetamodel M { ñ }\n";
    let err = parse_file("utf8.siv", src).unwrap_err();
    assert!(
        err.to_string().contains("unexpected character 'ñ'"),
        "got: {err}"
    );
}

#[test]
fn parser_rejects_duplicate_rule_clauses() {
    let src = r#"
metamodel M { entity X { a: Int } }
rule r on M {
  summary "first"
  summary "second"
  docs "d.md"
  invariant { for x: X assert x.a > 0 }
}
"#;
    let err = parse_file("dup.siv", src).unwrap_err();
    assert!(err.to_string().contains("duplicate 'summary'"));
}

#[test]
fn parser_accepts_negative_linear_scaling() {
    let src = r#"
metamodel M { entity X { a: Int b: Int } }
rule r on M {
  summary "neg scale"
  docs "d.md"
  invariant {
    for x: X
    assert x.a < -2 * x.b
  }
}
"#;
    let file = parse_file("neg_scale.siv", src).expect("should parse -2 * x.b");
    let env = typecheck_files(std::slice::from_ref(&file)).expect("should typecheck");
    let rule = file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) => Some(r),
            _ => None,
        })
        .unwrap();
    let lowered = lower_rule(&env, rule, &HashMap::new())
        .expect("should lower")
        .formula();
    let json = serde_json::to_string(&lowered).unwrap();
    assert!(json.contains("\"coeff\":-2"), "got: {json}");
}

#[test]
fn parser_accepts_trailing_commas_in_lists_and_args() {
    let src = r#"
metamodel M {
  entity Node { name: String }
  relation Node.calls(Node,)
}
predicate p(a: Node,) = a.name in ["x", "y",]
rule r(prefix: String = "a",) on M {
  summary "trailing commas"
  docs "d.md"
  invariant {
    for n: Node
    assert p(n,)
  }
}
"#;
    let file = parse_file("trailing.siv", src).expect("trailing commas should parse");
    typecheck_files(&[file]).expect("trailing commas example should typecheck");
}

#[test]
fn rejects_incompatible_types_in_reaches() {
    let src = r#"
metamodel M {
  entity Node { name: String }
  entity Table { name: String }
  relation Node.calls(Node)
}
rule r on M {
  summary "bad reaches"
  docs "d.md"
  invariant {
    for n: Node, t: Table
    forbid n.reaches(t, via: calls)
  }
}
"#;
    let file = parse_file("bad_reaches.siv", src).unwrap();
    let err = typecheck_files(&[file]).unwrap_err();
    assert!(
        err.to_string().contains("reaches() target") && err.to_string().contains("incompatible"),
        "got: {err}"
    );
}

#[test]
fn reports_subset_cycle_with_real_file_span() {
    let src = r#"
metamodel M {
  subset A of B
  subset B of A
}
"#;
    let file = parse_file("cycle.siv", src).unwrap();
    let err = typecheck_files(&[file]).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("cycle.siv:") && msg.contains("cyclic subset"),
        "got: {msg}"
    );
}

#[test]
fn predicate_cycle_only_blames_predicates_in_cycle() {
    let src = r#"
metamodel M { entity N { name: String } }
predicate caller(x: N) = a(x)
predicate a(x: N) = b(x)
predicate b(x: N) = a(x)
"#;
    let file = parse_file("pred_cycle.siv", src).unwrap();
    let err = typecheck_files(&[file]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("recursive predicate 'a'"), "got: {msg}");
    assert!(msg.contains("recursive predicate 'b'"), "got: {msg}");
    assert!(
        !msg.contains("recursive predicate 'caller'"),
        "caller should not be blamed: {msg}"
    );
}

#[test]
fn predicate_inlining_avoids_variable_capture() {
    let src = r#"
metamodel M {
  entity Migration { name: String }
  relation Migration.parents(Migration)
}
predicate is_head(m: Migration) =
  not exists child: Migration where child.parents(m)
rule r on M {
  summary "capture test"
  docs "d.md"
  invariant {
    for child: Migration
    assert is_head(child)
  }
}
"#;
    let file = parse_file("capture.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let rule = file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) => Some(r),
            _ => None,
        })
        .unwrap();
    let lowered = lower_rule(&env, rule, &HashMap::new()).unwrap().formula();
    let json = serde_json::to_string(&lowered).unwrap();
    // Inner `child` must be alpha-renamed (e.g. `child__1`) and call `.parents(child)`, NOT `child.parents(child)`
    assert!(json.contains("\"receiver\":\"child__1\""), "got: {json}");
    assert!(json.contains("\"args\":[\"child\"]"), "got: {json}");
}

#[test]
fn lowers_bare_bool_fields_and_params_and_scoped_relations() {
    let src = r#"
metamodel A {
  entity Node { active: Bool }
  relation Node.calls(Node)
}
metamodel B {
  entity Service { name: String }
  relation Service.calls(Service)
}
rule r(strict: Bool = true) on A {
  summary "bool and scoped rel"
  docs "d.md"
  invariant {
    for n: Node
    when strict and n.active
    assert acyclic(calls)
  }
}
"#;
    let file = parse_file("bool_scoped.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let rule = file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) => Some(r),
            _ => None,
        })
        .unwrap();
    let lowered = lower_rule(&env, rule, &HashMap::new())
        .expect("should lower cleanly")
        .formula();
    let json = serde_json::to_string(&lowered).unwrap();
    assert!(json.contains("A.Node.calls"), "got: {json}");
}

#[test]
fn subset_cycle_with_rule_relation_fails_without_hanging() {
    let src = r#"
metamodel M {
  entity Node { v: Int }
  subset A of B
  subset B of A
  relation Node.r(Node)
}
rule r on M {
  summary "s"
  docs "d"
  invariant {
    for x: A, n: Node
    assert n.r(x)
  }
}
"#;
    let file = parse_file("cycle_hang.siv", src).unwrap();
    let err = typecheck_files(std::slice::from_ref(&file))
        .expect_err("cyclic subsets must return an error without hanging");
    let msg = err.to_string();
    assert!(
        msg.contains("cycle"),
        "expected cycle diagnostic, got: {msg}"
    );
}

#[test]
fn quantifier_cannot_shadow_rule_parameter_and_predicate_does_not_leak_params() {
    // 1. Typechecker rejects quantifier variable shadowing rule parameter
    let shadow_src = r#"
metamodel M {
  entity Table { name: String }
  entity Column { name: String }
  relation Table.has(Column)
}
rule r(col: String = "tenant_id") on M {
  summary "shadow"
  docs "d.md"
  invariant {
    for t: Table
    assert exists col: Column where (t.has(col) and col.name == "tenant_id")
  }
}
"#;
    let shadow_file = parse_file("shadow_param.siv", shadow_src).unwrap();
    let err = typecheck_files(std::slice::from_ref(&shadow_file))
        .expect_err("quantifier shadowing a rule parameter must be rejected");
    assert!(
        err.to_string().contains("shadow"),
        "expected shadow error, got: {err}"
    );

    // 2. Predicate inlining must NOT let rule parameter `n` capture predicate parameter `n`
    let pred_src = r#"
metamodel M {
  entity N { v: Int }
}
predicate same(n: N, m: N) = n == m
rule r(n: Int = 3) on M {
  summary "pred param isolation"
  docs "d.md"
  invariant {
    for a: N, b: N
    when a.v == n
    assert same(a, b) or a.v == n
  }
}
"#;
    let pred_file = parse_file("pred_param_leak.siv", pred_src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&pred_file)).unwrap();
    let rule = pred_file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) => Some(r),
            _ => None,
        })
        .unwrap();
    let lowered = lower_rule(&env, rule, &HashMap::new()).unwrap().formula();
    let json = serde_json::to_string(&lowered).unwrap();
    // `same(a, b)` must lower to Var("a") == Var("b"), NOT Literal(Int(3)) == Var("b")
    assert!(
        json.contains(r#"{"Var":"a"}"#) && json.contains(r#"{"Var":"b"}"#),
        "rule parameter leaked into inlined predicate: {json}"
    );
}

#[test]
fn unresolved_relation_enum_and_missing_reaches_via_are_rejected_before_lowering() {
    // Name resolution happens once, in the typechecker: nothing unresolved can reach lowering.
    let src = |body: &str| {
        format!(
            r#"
metamodel M {{
  entity Node {{ v: Int }}
  relation Node.calls(Node)
}}
rule tmp on M {{ summary "s" docs "d" invariant {{ for a: Node, b: Node assert {body} }} }}
"#
        )
    };
    for (body, needle) in [
        ("a.nonexistent(b)", "no relation 'nonexistent'"),
        ("a.v == GhostEnum.Nope", "unknown variable 'GhostEnum'"),
        ("a.reaches(b)", "reaches() requires"),
    ] {
        let file = parse_file("bad.siv", &src(body)).unwrap();
        let err = typecheck_files(std::slice::from_ref(&file))
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{body}: {err}");
    }
}

#[test]
fn lowering_a_rule_the_typechecker_never_resolved_is_an_internal_error() {
    let src = r#"
metamodel M { entity Node { v: Int } }
rule a.ok on M { summary "s" docs "d" invariant { for n: Node assert n.v > 0 } }
rule b.other on M { summary "s" docs "d" invariant { for n: Node assert n.v > 1 } }
"#;
    let file = parse_file("a.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let Declaration::Rule(rule) = &file.declarations[1] else {
        panic!("expected rule");
    };
    let mut stranger = rule.clone();
    stranger.name = siv_ir::ast::QualIdent::new(
        vec!["not".into(), "declared".into()],
        siv_ir::Span::default(),
    );
    let err = lower_rule(&env, &stranger, &HashMap::new()).unwrap_err();
    assert!(matches!(err, siv_lang::LangError::Internal { .. }), "{err}");
}

#[test]
fn rejects_non_binary_relation_arities() {
    let nullary = r#"
metamodel M {
  entity Node { name: String }
  relation Node.ping()
}
"#;
    let f0 = parse_file("arity0.siv", nullary).unwrap();
    let e0 = typecheck_files(std::slice::from_ref(&f0))
        .expect_err("0-ary relation must be rejected in v1");
    assert!(e0.to_string().contains("arity 0"), "got: {e0}");

    let ternary = r#"
metamodel M {
  entity A { name: String }
  entity B { name: String }
  entity C { name: String }
  relation A.links(B, C)
}
"#;
    let f2 = parse_file("arity2.siv", ternary).unwrap();
    let e2 = typecheck_files(std::slice::from_ref(&f2))
        .expect_err("ternary relation must be rejected in v1");
    assert!(e2.to_string().contains("arity 2"), "got: {e2}");
}

#[test]
fn parses_typechecks_and_lowers_optional_fields_and_has_predicate() {
    let src = r#"
metamodel Net {
  entity Service {
    name: String
    timeout_ms?: Int
  }
  entity Tag {
    key: String
  }
  subset Edge of Service
  relation Service.has(Tag)
}

rule net.optional_timeout on Net {
  summary "If an edge service sets timeout_ms, it must be positive and tagged"
  docs "d.md"
  invariant {
    for s: Edge
    when has(s.timeout_ms)
    assert s.timeout_ms > 0 and exists t: Tag where s.has(t)
  }
}
"#;
    let file = parse_file("opt.siv", src).expect("optional field & has() should parse");
    let env = typecheck_files(std::slice::from_ref(&file)).expect("should typecheck");

    assert!(!env.is_field_optional("Net.Service", "name"));
    assert!(env.is_field_optional("Net.Service", "timeout_ms"));
    assert!(
        env.is_field_optional("Net.Edge", "timeout_ms"),
        "subsets must inherit field optionality from root entity"
    );

    let rule = file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) => Some(r),
            _ => None,
        })
        .unwrap();
    let lowered = lower_rule(&env, rule, &HashMap::new())
        .expect("should lower")
        .formula();
    let CoreFormula::Forall { body, .. } = lowered else {
        panic!("expected top-level Forall");
    };
    let CoreFormula::Implies(guard, _) = *body else {
        panic!("expected Implies for when-guard");
    };
    assert_eq!(
        *guard,
        CoreFormula::Has {
            var: "s".to_string(),
            field: "timeout_ms".to_string(),
        }
    );

    // Reject has() on undeclared field or non-entity parameter
    let bad_field = r#"
metamodel M { entity E { x?: Int } }
rule m.bad on M {
  summary "s"
  docs "d"
  invariant { for e: E assert has(e.missing) }
}
"#;
    let fb = parse_file("bad_field.siv", bad_field).unwrap();
    assert!(typecheck_files(std::slice::from_ref(&fb)).is_err());

    let bad_param = r#"
metamodel M { entity E { x?: Int } }
rule m.bad(p: Int = 1) on M {
  summary "s"
  docs "d"
  invariant { for e: E assert has(p.x) }
}
"#;
    let fp = parse_file("bad_param.siv", bad_param).unwrap();
    assert!(typecheck_files(std::slice::from_ref(&fp)).is_err());

    // Reject has() on a REQUIRED field
    let bad_req = r#"
metamodel M { entity E { n: Int  x?: Int } }
rule m.bad on M {
  summary "s"
  docs "d"
  invariant { for e: E assert has(e.n) }
}
"#;
    let fr = parse_file("bad_req.siv", bad_req).unwrap();
    let err_req = typecheck_files(std::slice::from_ref(&fr))
        .expect_err("has() on a required field must be rejected");
    assert!(err_req.to_string().contains("optional"), "got: {err_req}");

    // `has(e.x) == false` and `has(e.x) == true` must typecheck and lower cleanly
    let cmp_has = r#"
metamodel M { entity E { x?: Int } }
rule m.cmp_has on M {
  summary "s"
  docs "d"
  invariant { for e: E assert has(e.x) == false or has(e.x) == true }
}
"#;
    let fc = parse_file("cmp_has.siv", cmp_has).unwrap();
    let env_c = typecheck_files(std::slice::from_ref(&fc)).unwrap();
    let r_c = fc
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) => Some(r),
            _ => None,
        })
        .unwrap();
    let lowered_c = lower_rule(&env_c, r_c, &HashMap::new())
        .expect("has() == Bool must lower")
        .formula();
    assert!(matches!(lowered_c, CoreFormula::Forall { .. }));

    // Scenario omitting a required field must fail typecheck; omitting an optional field succeeds
    let missing_req_sc = r#"
metamodel M { entity S { n: Int  t?: Int } }
scenario missing_req on M expect pass {
  S a { t: 3 }
}
"#;
    let fsc_bad = parse_file("sc_bad.siv", missing_req_sc).unwrap();
    let err_sc = typecheck_files(std::slice::from_ref(&fsc_bad))
        .expect_err("scenario missing required field must fail typecheck");
    assert!(
        err_sc.to_string().contains("missing required field 'n'"),
        "got: {err_sc}"
    );

    let ok_opt_sc = r#"
metamodel M { entity S { n: Int  t?: Int } }
scenario ok_opt on M expect pass {
  S a { n: 1 }
}
"#;
    let fsc_ok = parse_file("sc_ok.siv", ok_opt_sc).unwrap();
    typecheck_files(std::slice::from_ref(&fsc_ok))
        .expect("scenario omitting optional field should typecheck");
}

#[test]
fn binder_filter_typechecks_enum_refs_and_field_enum_compatibility() {
    let mm = r#"
metamodel DataModel {
  enum DeletePolicy { Soft, Physical }
  entity Table {
    name: String
    schema: String
    delete_policy?: DeletePolicy
  }
}
"#;
    // Unknown 3-segment enum typo in override filter must fail typecheck
    let typo_enum = format!(
        "{mm}\nbinder b {{\n  override preset.t {{\n    exclude where delete_policy == DataModel.DeletPolicy.Soft\n    because \"typo\"\n  }}\n}}\n"
    );
    let f1 = parse_file("b1.siv", &typo_enum).unwrap();
    let e1 = typecheck_files(std::slice::from_ref(&f1))
        .expect_err("unknown 3-segment enum typo in binder filter must fail typecheck");
    assert!(
        e1.to_string().contains("DataModel.DeletPolicy.Soft"),
        "got: {e1}"
    );

    // Unknown variant on real enum must fail typecheck
    let typo_var = format!(
        "{mm}\nbinder b {{\n  bind x: postgres.Table where delete_policy == DeletePolicy.Sft as DataModel.Table\n}}\n"
    );
    let f2 = parse_file("b2.siv", &typo_var).unwrap();
    let e2 = typecheck_files(std::slice::from_ref(&f2))
        .expect_err("unknown enum variant in binder filter must fail typecheck");
    assert!(e2.to_string().contains("Sft"), "got: {e2}");

    // Comparing String field (`schema`) with Enum (`DeletePolicy.Soft`) must fail typecheck
    let bad_cmp = format!(
        "{mm}\nbinder b {{\n  bind x: postgres.Table where schema == DeletePolicy.Soft as DataModel.Table\n}}\n"
    );
    let f3 = parse_file("b3.siv", &bad_cmp).unwrap();
    let e3 = typecheck_files(std::slice::from_ref(&f3))
        .expect_err("String == Enum in binder filter must fail typecheck");
    assert!(
        e3.to_string().contains("cannot compare field 'schema'"),
        "got: {e3}"
    );

    // Comparing String field (`schema`) with Enum list (`in [DeletePolicy.Soft]`) must fail typecheck
    let bad_in = format!(
        "{mm}\nbinder b {{\n  bind x: postgres.Table where schema in [DeletePolicy.Soft] as DataModel.Table\n}}\n"
    );
    let f3b = parse_file("b3b.siv", &bad_in).unwrap();
    let e3b = typecheck_files(std::slice::from_ref(&f3b))
        .expect_err("String in [Enum] in binder filter must fail typecheck");
    assert!(
        e3b.to_string().contains("cannot compare field 'schema'"),
        "got: {e3b}"
    );

    // Capitalized non-enum dotted attribute (`Labels.app == "x"`) must NOT be falsely rejected as unknown enum
    let non_enum_cap = format!(
        "{mm}\nbinder b {{\n  bind x: k8s.Resource where Labels.app == \"billing\" as DataModel.Table\n}}\n"
    );
    let f_cap = parse_file("b_cap.siv", &non_enum_cap).unwrap();
    typecheck_files(std::slice::from_ref(&f_cap))
        .expect("capitalized non-enum dotted attribute should typecheck");

    // Valid enum comparisons (`==` and `in [...]`) in binder filter pass
    let ok = format!(
        "{mm}\nbinder b {{\n  bind x: postgres.Table where delete_policy == DeletePolicy.Soft and delete_policy in [DeletePolicy.Soft] as DataModel.Table\n}}\n"
    );
    let f4 = parse_file("b4.siv", &ok).unwrap();
    typecheck_files(std::slice::from_ref(&f4)).expect("valid enum filter should typecheck");
}

#[test]
fn filter_enforces_int_only_on_literals_and_rejects_mixed_in_lists() {
    let mm = r#"
metamodel M {
  entity Item { n: Int  s: String  b: Bool }
}
"#;
    let bad_cases = [
        ("n + \"bad\" < true", "arith/ordering non-Int literals"),
        ("\"a\" < 10", "ordering String literal"),
        ("2 * false == 0", "scaling Bool literal"),
        ("s in [1, \"a\"]", "mixed Int/String list"),
        ("\"a\" in [1, 2]", "String literal in Int list"),
        ("n + 1 in [\"a\", \"b\"]", "Int arith in String list"),
    ];
    for (expr, label) in bad_cases {
        let src = format!("{mm}\nbinder b {{\n  bind x: src.X where {expr} as M.Item\n}}\n");
        let f = parse_file("bad_filter.siv", &src).unwrap();
        assert!(
            typecheck_files(std::slice::from_ref(&f)).is_err(),
            "{label} ({expr}) must be rejected"
        );
    }

    let ok_src = format!(
        "{mm}\nbinder b {{\n  bind x: src.X where n + 1 < 10 and 2 * n >= 0 and n in [1, 2] as M.Item\n}}\n"
    );
    let f_ok = parse_file("ok_filter.siv", &ok_src).unwrap();
    typecheck_files(std::slice::from_ref(&f_ok)).expect("valid Int filter must typecheck");
}

#[test]
fn exception_reaches_call_honors_multi_target_order() {
    let make = |targets: &str| {
        format!(
            r#"
metamodel M1 {{
  entity A {{ id: Int }}
}}
metamodel M2 {{
  entity B {{ id: Int }}
  relation B.next(B)
}}
rule m.r on M2 {{
  summary "s"
  docs "d.md"
  invariant {{ for b: B assert b.id > 0 }}
}}
binder b {{
  bind x: src.X as {targets}
}}
exceptions ex {{
  except m.r for x when b.reaches(b, via: next) because "ok"
}}
"#
        )
    };
    for targets in ["M1.A, M2.B", "M2.B, M1.A"] {
        let f = parse_file("reaches_exc.siv", &make(targets)).unwrap();
        typecheck_files(std::slice::from_ref(&f))
            .unwrap_or_else(|e| panic!("targets '{targets}' must typecheck: {e}"));
    }
}

#[test]
fn duplicate_metamodel_in_on_clause_is_deduplicated() {
    let src = r#"
metamodel M1 {
  entity T { n: Int }
}
rule m.r on M1, M1 {
  summary "s"
  docs "d.md"
  invariant { for t: T assert t.n >= 0 }
}
scenario s on M1, M1 expect pass {
  T t { n: 1 }
}
"#;
    let f = parse_file("dup_on.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&f)).expect("on M1, M1 must not be ambiguous");
    let keys: Vec<&String> = env.entity_fields.keys().collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "entity_fields must iterate deterministically");
}

#[test]
fn homonymous_enums_in_binder_filters_match_any_compatible_enum() {
    let mm = r#"
metamodel M1 {
  enum Status { Active, Dead }
  entity Item1 { status: Status }
}
metamodel M2 {
  enum Status { Active, Archived }
  entity Item2 { status: Status }
}
"#;
    let ok = format!(
        "{mm}\nbinder b {{\n  bind a: src.A where status == Status.Active and status in [Status.Active] as M2.Item2\n}}\n"
    );
    let f_ok = parse_file("hom_ok.siv", &ok).unwrap();
    typecheck_files(std::slice::from_ref(&f_ok)).expect(
        "M2.Item2.status == Status.Active must accept M2.Status even though M1.Status sorts first",
    );

    let bad =
        format!("{mm}\nbinder b {{\n  bind a: src.A where status == Status.Dead as M2.Item2\n}}\n");
    let f_bad = parse_file("hom_bad.siv", &bad).unwrap();
    let err = typecheck_files(std::slice::from_ref(&f_bad))
        .expect_err("M2.Item2.status == Status.Dead must fail because only M1.Status has Dead");
    assert!(
        err.to_string().contains("cannot compare field 'status'"),
        "got: {err}"
    );
}

#[test]
fn exception_binding_ambiguity_matches_merger_rules() {
    let base = r#"
metamodel M { entity Service { n: Int } }
rule m.r on M {
  summary "s"
  docs "d.md"
  invariant { for s: Service assert s.n > 0 }
}
"#;
    // Duplicate short label across two binders
    let dup_label = format!(
        "{base}\nbinder b1 {{ bind shared: src.A as M.Service }}\nbinder b2 {{ bind shared: src.B as M.Service }}\nexceptions ex {{ except m.r for shared because \"ambig\" }}\n"
    );
    let f1 = parse_file("dup_label.siv", &dup_label).unwrap();
    let e1 = typecheck_files(std::slice::from_ref(&f1))
        .expect_err("duplicate short binding label must fail typecheck");
    assert!(
        e1.to_string().contains("ambiguous binding name 'shared'"),
        "got: {e1}"
    );

    // Collision between short label and unfiltered source type
    let label_vs_src = format!(
        "{base}\nbinder b1 {{ bind Service: src.A as M.Service }}\nbinder b2 {{ bind Service as M.Service }}\nexceptions ex {{ except m.r for Service because \"ambig\" }}\n"
    );
    let f2 = parse_file("label_vs_src.siv", &label_vs_src).unwrap();
    let e2 = typecheck_files(std::slice::from_ref(&f2)).expect_err(
        "collision between binding label and source type must fail typecheck (matching merger)",
    );
    assert!(
        e2.to_string()
            .contains("ambiguous between a binding label and source type 'Service'"),
        "got: {e2}"
    );
}

#[test]
fn rejects_direct_comparison_of_optional_bool_field_with_compound_formula() {
    let base = r#"
metamodel M {
  entity E {
    opt_b?: Bool
    req_b: Bool
    name: String
    n: Int
  }
}
predicate pred_false(e: E) = not true
"#;

    let rejected_bodies = [
        "x.opt_b == (not true)",
        "(not true) == x.opt_b",
        "x.opt_b != pred_false(x)",
        "x.opt_b == (x.n > 0)",
        "x.opt_b == has(x.opt_b)",
        "true == x.opt_b == (not false)",
    ];
    for body in rejected_bodies {
        let src = format!(
            "{base}\nrule m.bad on M {{\n  summary \"s\"\n  docs \"d.md\"\n  invariant {{ for x: E assert {body} }}\n}}\n"
        );
        let f = parse_file("opt_bool_bad.siv", &src).unwrap();
        let err = typecheck_files(std::slice::from_ref(&f))
            .expect_err(&format!("`{body}` must be rejected at typecheck time"))
            .to_string();
        assert!(
            err.contains("explicit has(x.opt_b)"),
            "`{body}`: unexpected error: {err}"
        );
    }

    // Binder filter targeting M.E must also reject comparing optional Bool field with compound formula.
    for filter in [
        "opt_b == (not true)",
        "has(x.opt_b) == opt_b",
        r#"opt_b == contains(name, "x")"#,
        r#"starts_with(name, "x") != opt_b"#,
        r#"opt_b != ends_with(name, "x")"#,
    ] {
        let src = format!("{base}\nbinder b {{\n  bind sel: src.Raw where {filter} as M.E\n}}\n");
        let f = parse_file("opt_bool_filter_bad.siv", &src).unwrap();
        let err = typecheck_files(std::slice::from_ref(&f))
            .expect_err(&format!("binder filter `{filter}` must be rejected"))
            .to_string();
        assert!(
            err.contains("cannot compare optional Bool field"),
            "`{filter}`: unexpected error: {err}"
        );
    }

    let valid = format!(
        r#"{base}
binder b {{
  bind sel: src.Raw where req_b == contains(name, "x") as M.E
}}"#
    );
    let f = parse_file("required_bool_filter.siv", &valid).unwrap();
    typecheck_files(&[f]).expect("a required Bool still accepts a text comparison");

    let accepted_bodies = [
        "has(x.opt_b) and x.opt_b == false",
        "has(x.opt_b) and x.opt_b == p_bool",
        "has(x.opt_b) and has(y.opt_b) and x.opt_b == y.opt_b",
        "has(x.opt_b) and x.opt_b == pred_false(x)",
        "x.req_b == (not true)",
        "has(x.opt_b) == (not true)",
        "has(x.opt_b) and x.opt_b",
        "has(x.opt_b) and not x.opt_b",
    ];
    for body in accepted_bodies {
        let src = format!(
            "{base}\nrule m.ok(p_bool: Bool = false) on M {{\n  summary \"s\"\n  docs \"d.md\"\n  invariant {{ for x: E, y: E assert {body} }}\n}}\n"
        );
        let f = parse_file("opt_bool_ok.siv", &src).unwrap();
        typecheck_files(std::slice::from_ref(&f))
            .unwrap_or_else(|e| panic!("`{body}` must be accepted: {e}"));
    }

    let ok_filter = format!(
        "{base}\nbinder b {{\n  bind sel: src.Raw where opt_b == false and req_b == (not true) and has(x.opt_b) == (not false) as M.E\n}}\n"
    );
    let f_ok = parse_file("opt_bool_filter_ok.siv", &ok_filter).unwrap();
    typecheck_files(std::slice::from_ref(&f_ok))
        .expect("valid Bool binder filter should typecheck");
}

#[test]
fn resolve_params_rejects_type_mismatch_enum_ref_and_unknown_override() {
    let src = r#"
metamodel M {
  entity Item { v: Int }
}
rule m.min(threshold: Int = 5, tag: String = "a") on M {
  summary "min"
  docs "d.md"
  invariant { for i: Item assert i.v >= threshold }
}
"#;
    let f = parse_file("rp.siv", src).unwrap();
    let rule = f
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) => Some(r),
            _ => None,
        })
        .unwrap();

    // Wrong primitive type
    let mut bad_ty = HashMap::new();
    bad_ty.insert("threshold".to_string(), Literal::String("10".into()));
    let err = siv_lang::resolve_params(rule, &bad_ty)
        .expect_err("String override for Int parameter must fail");
    assert!(
        err.to_string().contains("threshold") && err.to_string().contains("Int"),
        "got: {err}"
    );

    // EnumRef override
    let mut bad_enum = HashMap::new();
    bad_enum.insert(
        "tag".to_string(),
        Literal::EnumRef(siv_ir::ast::QualIdent::new(
            vec!["Status".into(), "Active".into()],
            siv_ir::Span::default(),
        )),
    );
    let err = siv_lang::resolve_params(rule, &bad_enum)
        .expect_err("EnumRef override for String parameter must fail");
    assert!(
        err.to_string().contains("tag") && err.to_string().contains("Enum"),
        "got: {err}"
    );

    // Unknown override key
    let mut unknown = HashMap::new();
    unknown.insert("nonexistent".to_string(), Literal::Int(1));
    let err = siv_lang::resolve_params(rule, &unknown)
        .expect_err("unknown parameter override key must fail");
    assert!(err.to_string().contains("nonexistent"), "got: {err}");
}

#[test]
fn prohibition_is_explicit_and_uses_a_selection_instead_of_an_assertion() {
    let source = |decl: &str, invariant: &str| {
        format!(
            r#"metamodel M {{ entity Call {{ raw: Bool }} }}
        {decl} m.reject on M {{ summary "Rejected" docs "d.md" invariant {{ {invariant} }} }}"#
        )
    };
    let file = parse_file(
        "p.siv",
        &source(
            "prohibition rule",
            "for a: Call, b: Call when a.raw and b.raw",
        ),
    )
    .unwrap();
    typecheck_files(&[file]).unwrap();
    for (decl, body, message) in [
        ("rule", "for a: Call forbid true", "prohibition rule"),
        ("prohibitions rule", "for a: Call", "'prohibition'"),
        ("prohibition rule", "", "requires a 'for'"),
        (
            "prohibition rule",
            "for a: Call assert a.raw",
            "without 'assert' or 'forbid'",
        ),
        (
            "prohibition rule",
            "for a: Call when a.raw forbid true",
            "without 'assert' or 'forbid'",
        ),
    ] {
        let err = parse_file("p.siv", &source(decl, body))
            .unwrap_err()
            .to_string();
        assert!(err.contains(message), "{err}");
    }
    let file = parse_file(
        "p.siv",
        &source("prohibition rule", "for a: Call when a.unknown"),
    )
    .unwrap();
    assert!(typecheck_files(&[file]).is_err());
}

#[test]
fn exists_type_and_parameter_scaling_lower_to_ordinary_quantifiers_and_constants() {
    let src = r#"
metamodel M {
  entity Job { cost: Int }
  subset Test of Job
}
rule compact(rate: Int = 2) on M {
  summary "bounded cost" docs "d"
  invariant { for j: Job assert exists(M.Test) and rate * j.cost <= count(t: Test) }
}
rule expanded on M {
  summary "bounded cost" docs "d"
  invariant { for j: Job assert (exists witness: Test where true) and -3 * j.cost <= count(t: Test) }
}
"#;
    let file = parse_file("linear.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let Declaration::Rule(compact) = &file.declarations[1] else {
        panic!()
    };
    let Declaration::Rule(expanded) = &file.declarations[2] else {
        panic!()
    };
    let overrides = HashMap::from([("rate".into(), Literal::Int(-3))]);
    let lower = |rule, params| lower_rule(&env, rule, params).unwrap().formula();
    let defaults = HashMap::new();
    let default = lower(compact, &defaults);
    let overridden = lower(compact, &overrides);
    assert_ne!(default, overridden);
    assert_eq!(overridden, lower(expanded, &defaults));
    assert_eq!(
        compact.invariant.body.to_string(),
        "exists(M.Test) and rate * j.cost <= count(t: Test)"
    );
}

#[test]
fn coefficients_require_int_rule_parameters_and_cannot_be_raw_filter_attributes() {
    for (term, message) in [
        ("flag * j.cost", "Int rule parameter"),
        ("j * j.cost", "Int rule parameter"),
        ("missing * j.cost", "Int rule parameter"),
        ("rate * flag", "requires Int operand"),
    ] {
        let src = format!(
            r#"
metamodel M {{ entity Job {{ cost: Int }} }}
rule r(flag: Bool = true, rate: Int = 2) on M {{
  summary "bad" docs "d" invariant {{ for j: Job assert {term} > 0 }}
}}
"#
        );
        let file = parse_file("bad.siv", &src).unwrap();
        let errors = typecheck_files(&[file]).unwrap_err();
        assert!(errors.to_string().contains(message), "{term}: {errors:?}");
    }
    for condition in ["cost * units > 3", "exists(Job)"] {
        let src =
            format!(r#"rule r on M {{ summary "s" docs "d" invariant {{ assert {condition} }} }}"#);
        let file = parse_file("filter.siv", &src).unwrap();
        let Declaration::Rule(rule) = &file.declarations[0] else {
            panic!()
        };
        assert!(!siv_lang::filter_shape_errors(&rule.invariant.body).is_empty());
    }
}

#[test]
fn shorthand_preserves_contextual_predicate_calls_and_resolves_only_declared_types() {
    let src = r#"
metamodel M { entity Task { active: Bool } }
predicate exists(t: Task) = t.active
rule r on M {
  summary "s" docs "d"
  invariant { for witness: Task assert (exists(Task)) == exists(witness) }
}
"#;
    let file = parse_file("context.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let Declaration::Rule(rule) = &file.declarations[2] else {
        panic!()
    };
    let formula = lower_rule(&env, rule, &HashMap::new()).unwrap().formula();
    assert!(formula.to_string().contains("exists witness__1: M.Task"));
    assert_eq!(
        rule.invariant.body.to_string(),
        "(exists(Task)) == exists(witness)"
    );
    let bad = parse_file(
        "context.siv",
        &src.replace("exists(Task)", "exists(Unknown)"),
    )
    .unwrap();
    assert!(
        typecheck_files(&[bad])
            .unwrap_err()
            .to_string()
            .contains("Unknown")
    );
}

#[test]
fn per_rule_scenario_expectations_are_nonempty_unique_and_resolved() {
    let source = |expect: &str| {
        format!(
            r#"
        metamodel M {{ entity T {{ n: Int }} }}
        rule app.large on M {{ summary "large" docs "d" invariant {{ for t: T assert t.n < 42 }} }}
        scenario check on M expect {{ {expect} }} {{ T t {{ n: 43 }} }}
    "#
        )
    };
    for bad in ["", "app.large: maybe", "app.large: pass, app.large: fail"] {
        assert!(parse_file("test.siv", &source(bad)).is_err(), "{bad}");
    }
    let typo = parse_file("test.siv", &source("app.lagre: fail")).unwrap();
    let error = typecheck_files(&[typo]).unwrap_err().to_string();
    assert!(error.contains("unknown rule 'app.lagre'"), "{error}");
    let valid = parse_file("test.siv", &source("app.large: fail")).unwrap();
    typecheck_files(&[valid]).unwrap();
}

#[test]
fn scalar_predicates_inline_hygienically_and_keep_scaling_linear() {
    let src = r#"
metamodel M { entity T { tag: String count: Int } }
predicate more(k: Int, n: Int) = k * n > 4
predicate accepted(x: String, y: Bool) = y and x in ["read", "write"]
predicate wraps(t: T, n: Int) =
    accepted(t.tag, more(n, t.count)) and (exists item: T where item.tag == t.tag)
rule r(scale: Int = 4) on M {
    summary "s" docs "d"
    invariant { for item: T assert wraps(item, scale) and more(3, item.count + 1) }
}
"#;
    let file = parse_file("scalar.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let Declaration::Rule(rule) = file.declarations.last().unwrap() else {
        panic!()
    };
    let lowered = lower_rule(
        &env,
        rule,
        &HashMap::from([("scale".into(), Literal::Int(11))]),
    )
    .unwrap()
    .formula();
    let json = serde_json::to_string(&lowered).unwrap();
    for fragment in ["item__1", "read", "write", "11"] {
        assert!(json.contains(fragment), "{json}");
    }
    for (bad, expected) in [
        ("more(item.count, item.count)", "Int rule parameter"),
        ("more(true, 1)", "expects 'Int'"),
        ("accepted(item, true)", "expects 'String'"),
        ("accepted(item.tag, 1)", "expects 'Bool'"),
        ("accepted(item.tag, missing)", "missing"),
    ] {
        let text = src.replace("wraps(item, scale) and more(3, item.count + 1)", bad);
        let errors = typecheck_files(&[parse_file("bad.siv", &text).unwrap()]).unwrap_err();
        assert!(errors.to_string().contains(expected), "{errors}");
    }
}

#[test]
fn boolean_membership_accepts_inlined_temporal_formulas_only_with_boolean_lists() {
    let src = r#"
metamodel M { entity T { name: String } }
predicate accepted(ok: Bool) = ok in [true]
temporal rule r on M {
    summary "s" docs "d"
    invariant { for t: T assert accepted(modified(t)) and deleted(t) in [false] }
}
"#;
    let file = parse_file("membership.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let Declaration::Rule(rule) = file.declarations.last().unwrap() else {
        panic!()
    };
    lower_rule(&env, rule, &HashMap::new()).unwrap();
    let bad = src.replace("[true]", "[1]");
    let err = typecheck_files(&[parse_file("bad.siv", &bad).unwrap()]).unwrap_err();
    assert!(
        err.to_string().contains("cannot test membership of Bool"),
        "{err}"
    );
}

#[test]
fn optional_scalar_arguments_need_an_explicit_guard_for_the_same_binding() {
    let check = |condition: &str| {
        let src = format!(
            r#"
metamodel M {{ entity T {{ n?: Int enabled?: Bool }} }}
predicate positive(n: Int) = n > 0
predicate active(value: Bool) = value
predicate other(t: T) = positive(t.n)
rule r on M {{
    summary "s" docs "d"
    invariant {{ for t: T, u: T {condition} }}
}}
"#
        );
        let src = if condition.contains("other(") {
            src
        } else {
            src.replace("predicate other(t: T) = positive(t.n)", "")
        };
        typecheck_files(&[parse_file("optional.siv", &src).unwrap()])
    };
    for good in [
        "when has(t.n) assert positive(t.n)",
        "assert has(t.n) and positive(t.n + 1)",
        "when has(t.n) and has(u.n) assert positive(t.n - u.n)",
        "assert has(t.enabled) and active(t.enabled)",
    ] {
        check(good).unwrap_or_else(|e| panic!("{good}: {e}"));
    }
    for bad in [
        "assert positive(t.n)",
        "assert positive(t.n + 1)",
        "assert positive(t.n) and has(t.n)",
        "assert has(t.n) or positive(t.n)",
        "assert has(t.n) implies positive(t.n)",
        "when not has(t.n) assert positive(t.n)",
        "when has(t.n) assert positive(u.n)",
        "when has(t.n) assert exists t: T where positive(t.n)",
        "assert active(t.enabled)",
        "assert has(t.n) and other(t)",
        "when has(t.n) assert other(t)",
        "when has(u.n) assert other(t)",
    ] {
        let e = check(bad).unwrap_err();
        assert!(e.to_string().contains("explicit has("), "{bad}: {e}");
    }
}

#[test]
fn optional_comparisons_and_filters_require_positive_presence() {
    let check = |body| {
        let src = format!(
            r#"
metamodel M {{ entity T {{ n?: Int tag?: String b?: Bool }} }}
rule r on M {{
    summary "s"
    docs "d"
    invariant {{ for t: T {body} }}
}}
"#
        );
        typecheck_files(&[parse_file("guard.siv", &src).unwrap()])
    };
    for good in [
        "when has(t.n) assert 0 < t.n < 10",
        "assert has(t.n) and has(t.tag) and (t.n > 0 or t.tag == \"other\")",
        "assert not (has(t.tag) and t.tag in [\"other\"])",
        "assert has(t.b) and t.b",
        "assert count(u: T where has(u.n) and u.n > 0) > 0",
        "assert sum(u.n for u: T where has(u.b) and u.b) > 0",
        "when has(t.n) assert sum(u.n + t.n for u: T) > 0",
        "assert has(t.n) and max(t.n + u.n for u: T) > 0",
        "assert sum(t.n for t: T) > 0",
        "assert sum(u.n + min(t.n for t: T) for u: T) > 0",
        "assert exists u: T where (has(u.n) and u.n > 0)",
        "assert forall u: T where (not (has(u.n) and u.n <= 0))",
        "assert forall u: T where (has(u.n) and u.n > 0)",
        "assert forall u: T where (has(u.b) implies (has(u.n) and u.n > 0))",
    ] {
        check(good).unwrap_or_else(|e| panic!("{good}: {e}"));
    }
    for bad in [
        "assert t.n > 0",
        "assert has(t.n) == true and t.n > 0",
        "assert forall u: T where (has(u.n) implies u.n > 0)",
        "assert forall u: T where (not has(u.n) or u.n > 0)",
        "assert t.tag in [\"other\"]",
        "assert not t.b",
        "assert sum(u.n for u: T where u.b) > 0",
        "assert sum(u.n + t.n for u: T) > 0",
        "assert min(t.n for u: T) > 0",
        "assert max(t.n + u.n for u: T where has(u.n)) > 0",
        "assert sum(min(u.n + v.n for v: T) for u: T) > 0",
        "when has(t.n) assert forall t: T where sum(u.n + t.n for u: T) > 0",
        "assert (has(t.n) or true) and t.n > 0",
        "when has(t.n) assert forall t: T where t.n > 0",
        "when has(t.n) assert count(u: T where u.n > 0) > 0",
    ] {
        let error = check(bad).unwrap_err();
        assert!(
            error.to_string().contains("explicit has("),
            "{bad}: {error}"
        );
    }
}

#[test]
fn predicate_field_guards_are_local_even_across_aliases_and_nested_calls() {
    let check = |predicates: &str, condition: Option<&str>| {
        let mut src = format!("metamodel M {{ entity T {{ n?: Int }} }}\n{predicates}\n");
        if let Some(body) = condition {
            src.push_str(&format!(
                r#"rule r on M {{ summary "s" docs "d" invariant {{ for t: T, u: T {body} }} }}"#
            ));
        }
        typecheck_files(&[parse_file("predicates.siv", &src).unwrap()])
    };
    for condition in [
        None,
        Some("when has(t.n) assert both(t,t)"),
        Some("when has(t.n) and has(u.n) assert both(t,u)"),
        Some("assert has(t.n) and both(t,t)"),
    ] {
        let err = check(
            "predicate both(a: T, b: T) = has(a.n) and b.n > 0",
            condition,
        )
        .unwrap_err();
        assert!(err.to_string().contains("explicit has(b.n)"), "{err}");
        check(
            "predicate both(a: T, b: T) = has(a.n) and has(b.n) and b.n > a.n",
            condition,
        )
        .unwrap();
    }
    for condition in [None, Some("assert outer(t)")] {
        let err = check(
            "predicate inner(i: T) = i.n > 0\npredicate outer(o: T) = has(o.n) and inner(o)",
            condition,
        )
        .unwrap_err();
        assert!(err.to_string().contains("explicit has(i.n)"), "{err}");
        check(
            "predicate inner(n: Int) = n > 0\npredicate outer(o: T) = has(o.n) and inner(o.n)",
            condition,
        )
        .unwrap();
    }
}

#[test]
fn temporal_predicate_names_do_not_change_meaning_with_the_call_site() {
    for name in ["added", "modified", "deleted"] {
        let check = |source: &str| typecheck_files(&[parse_file("name.siv", source).unwrap()]);
        let declarations = format!(
            "metamodel M {{ entity File {{ {name}: Bool }} }}\npredicate {name}(x: File) = x.{name}\n"
        );
        for caller in ["", "rule", "temporal rule"] {
            let mut source = declarations.clone();
            if !caller.is_empty() {
                source.push_str(&format!(
                    r#"{caller} m.guard on M {{ summary "guard" docs "d" invariant {{ for f: File assert {name}(f) }} }}"#
                ));
            }
            let err = check(&source).unwrap_err().to_string();
            assert!(
                err.contains(&format!("'{name}' is a built-in temporal predicate")),
                "{err}"
            );
            assert!(err.contains("Rename"), "{err}");
            // The matching field stays valid, including inside the renamed predicate.
            check(&source.replace(&format!("{name}("), &format!("is_{name}("))).unwrap();
        }
    }
}

#[test]
fn project_exceptions_cannot_exempt_temporal_rules() {
    for target in [
        "for functions",
        r#"fingerprint "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa""#,
    ] {
        let src = format!(
            r#"
        metamodel Code {{ entity Function {{ complexity: Int }} }}
        temporal rule code.limit on Code {{
            summary "Limit complexity" docs "d"
            invariant {{ for f: Function assert f.complexity <= 15 }}
        }}
        binder src {{ bind functions: raw.Function as Code.Function }}
        exceptions app {{ except legacy on code.limit {target} because "prior approval" }}
        "#
        );
        let check = |s: &str| typecheck_files(&[parse_file("exceptions.siv", s).unwrap()]);
        let error = check(&src).unwrap_err().to_string();
        assert!(error.contains("temporal rule 'code.limit'"), "{error}");
        check(&src.replace("temporal rule", "rule")).unwrap();
    }
}

#[test]
fn literal_text_predicates_resolve_after_inlining_and_require_optional_guards() {
    let src = r#"
metamodel M { entity T { tag?: String other: String n: Int } }
predicate prefixed(value: String, needle: String) = starts_with(value, needle)
rule filter(prefix: String = "test") on M {
  summary "s" docs "d"
  invariant { for t: T when has(t.tag) assert prefixed(t.tag,prefix) and ends_with(t.tag,"_fn") and not contains(t.tag,"_tmp") }
}
"#;
    let file = parse_file("text.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let Declaration::Rule(rule) = file.declarations.last().unwrap() else {
        panic!()
    };
    let lowered = lower_rule(
        &env,
        rule,
        &HashMap::from([("prefix".into(), Literal::String("é".into()))]),
    )
    .unwrap()
    .formula()
    .to_string();
    assert!(
        lowered.contains("starts_with(") && lowered.contains("é") && !lowered.contains("prefixed"),
        "{lowered}"
    );
    for (from, to, reason) in [
        ("when has(t.tag) ", "", "has("),
        (
            "prefixed(t.tag,prefix)",
            "prefixed(t.tag,t.other)",
            "fixed rule parameter",
        ),
        (
            "prefixed(t.tag,prefix)",
            "starts_with(t.tag, t.tag)",
            "fixed rule parameter",
        ),
        (
            "prefixed(t.tag,prefix)",
            "contains(t.n, prefix)",
            "expects String",
        ),
        (
            "prefixed(t.tag,prefix)",
            "ends_with(t.tag, 1)",
            "expects String",
        ),
        (
            "prefixed(t.tag,prefix)",
            "starts_with(t.tag)",
            "two positional",
        ),
        (
            "prefixed(t.tag,prefix)",
            "contains(t.tag, needle: prefix)",
            "two positional",
        ),
        (
            "predicate prefixed",
            "predicate contains(x: String) = true\npredicate prefixed",
            "built-in text predicate",
        ),
    ] {
        let file = parse_file("wrong.siv", &src.replace(from, to)).unwrap();
        let err = typecheck_files(&[file]).unwrap_err().to_string();
        assert!(err.contains(reason), "{to}: {err}");
    }
}
