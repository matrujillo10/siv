//! Language-completeness checks: `implies`, duplicate declarations, statically checked
//! composition (`ruleset` / `binder` / `exceptions`) and diagnostic wording.

use siv_ir::ast::{Declaration, ExprKind};
use siv_ir::ir::{CoreCmpOp, CoreFormula, CoreTerm};
use siv_lang::{LangError, lower_rule, parse_file, typecheck_files};
use std::collections::HashMap;

/// Parses every `(file name, source)` pair and typechecks them together.
fn check(sources: &[(&str, &str)]) -> Result<(), LangError> {
    let files: Vec<_> = sources
        .iter()
        .map(|(name, src)| parse_file(name, src).unwrap_or_else(|e| panic!("{name}: {e}")))
        .collect();
    typecheck_files(&files).map(|_| ())
}

/// Typechecks one source and returns the rendered error, panicking when it is accepted.
fn type_error(src: &str) -> String {
    match check(&[("t.siv", src)]) {
        Ok(()) => panic!("expected a type error for:\n{src}"),
        Err(e) => e.to_string(),
    }
}

fn assert_has(err: &str, needles: &[&str]) {
    for n in needles {
        assert!(err.contains(n), "expected `{n}` in error:\n{err}");
    }
}

fn first_rule(file: &siv_ir::ast::SivFile) -> &siv_ir::ast::RuleDecl {
    file.declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) => Some(r),
            _ => None,
        })
        .expect("a rule")
}

// ---------------------------------------------------------------------------
// implies (M-LANG-5)
// ---------------------------------------------------------------------------

/// Parses `body` as the invariant body of a rule over Bool params `a b c d` and returns its
/// span-independent structural key.
fn body_key(body: &str) -> String {
    let src = format!(
        "metamodel M {{ entity T {{ x: Int }} }}\n\
         rule r(a: Bool, b: Bool, c: Bool, d: Bool) on M {{\n\
           summary \"s\"\n docs \"d\"\n invariant {{ assert {body} }}\n}}\n"
    );
    let file = parse_file("p.siv", &src).unwrap_or_else(|e| panic!("{body}: {e}"));
    first_rule(&file).invariant.body.structural_key()
}

#[test]
fn implies_has_lowest_precedence_below_or_and_not() {
    assert_eq!(
        body_key("a implies b or c"),
        "Implies(Var(a),Or(Var(b),Var(c)))"
    );
    assert_eq!(
        body_key("a or b implies c"),
        "Implies(Or(Var(a),Var(b)),Var(c))"
    );
    assert_eq!(
        body_key("a and b implies c and d"),
        "Implies(And(Var(a),Var(b)),And(Var(c),Var(d)))"
    );
    assert_eq!(body_key("not a implies b"), "Implies(Not(Var(a)),Var(b))");
}

#[test]
fn implies_is_right_associative_and_parentheses_override() {
    assert_eq!(
        body_key("a implies b implies c"),
        "Implies(Var(a),Implies(Var(b),Var(c)))"
    );
    assert_eq!(
        body_key("(a implies b) implies c"),
        "Implies(Implies(Var(a),Var(b)),Var(c))"
    );
    assert_eq!(
        body_key("a implies (b or c) implies d"),
        "Implies(Var(a),Implies(Or(Var(b),Var(c)),Var(d)))"
    );
}

#[test]
fn quantifier_scope_errors_point_at_the_connective_and_show_both_readings() {
    for kind in ["exists", "forall"] {
        for op in ["and", "or", "implies"] {
            let src = format!("predicate test() = not {kind} a: T, b: U where a.f(b)\n  {op} true");
            let LangError::Parse { span, message } = parse_file("q.siv", &src).unwrap_err() else {
                panic!("expected a parse error for {src}");
            };
            assert_eq!((span.line, span.col), (2, 3));
            assert_has(
                &message,
                &[
                    "ambiguous scope",
                    &format!("{kind} x: T where (P {op} Q)"),
                    &format!("({kind} x: T where P) {op} Q"),
                ],
            );
            let inside = body_key(&format!("{kind} x: T where (a {op} b)"));
            assert_eq!(inside, body_key(&format!("({kind} x: T where a {op} b)")));
            assert_ne!(inside, body_key(&format!("({kind} x: T where a) {op} b")));
        }
    }
}

#[test]
fn outer_delimiters_do_not_resolve_the_scope_of_a_nested_quantifier() {
    for expr in [
        "(not exists x: T where a and b)",
        "(a or forall x: T where b implies c)",
        "(exists x: T where a and exists y: T where b or c)",
        "forall x: T where (a or b) implies c",
        "p(exists x: T where a and b)",
        "count(y: T where exists x: T where a and b) > 0",
    ] {
        let src = format!("predicate test() = {expr}");
        let err = parse_file("q.siv", &src).unwrap_err();
        assert_has(&err.to_string(), &["ambiguous scope"]);
    }
    // The short form and a tail quantifier have unambiguous boundaries.
    for expr in [
        "(exists(T) and a)",
        "a and not exists x: T where b",
        "exists x: T where (a and exists y: T where (b or c))",
        "count(y: T where (exists x: T where a) and b) > 0",
    ] {
        body_key(expr);
    }
}

#[test]
fn implies_in_quantifier_body_binds_loosest_so_where_is_the_body() {
    // `forall x: T where (cond implies prop)`: the whole `cond implies prop` is the body.
    let src = r#"
metamodel M { entity T { x: Int  y: Int } }
rule r on M {
  summary "s"
  docs "d"
  invariant { assert forall t: T where (t.x > 0 implies t.y > 0) }
}
"#;
    let file = parse_file("q.siv", src).unwrap();
    let ExprKind::Quant { body, .. } = &first_rule(&file).invariant.body.kind else {
        panic!("expected quantifier");
    };
    assert!(matches!(body.kind, ExprKind::Implies(..)), "got {body:?}");
}

#[test]
fn implies_missing_right_operand_is_a_parse_error() {
    let src = "metamodel M { entity T { x: Int } }\n\
               rule r(a: Bool) on M { summary \"s\" docs \"d\" invariant { assert a implies } }\n";
    let err = parse_file("p.siv", src).unwrap_err();
    assert!(matches!(err, LangError::Parse { .. }), "got {err}");
}

#[test]
fn implies_requires_bool_operands() {
    let rule = |body: &str| {
        format!(
            "metamodel M {{ entity T {{ x: Int  s: String }} }}\n\
             rule r(a: Bool) on M {{ summary \"s\" docs \"d\" invariant {{ for t: T assert {body} }} }}\n"
        )
    };
    assert_has(
        &type_error(&rule("t.x implies a")),
        &["expected Bool expression, found Int"],
    );
    assert_has(
        &type_error(&rule("a implies t.s")),
        &["expected Bool expression, found String"],
    );
    assert_has(
        &type_error(&rule("a implies t.x + 1")),
        &["expected Bool expression, found Int"],
    );
    check(&[("ok.siv", &rule("a implies t.x > 0"))]).expect("Bool operands are accepted");
}

#[test]
fn implies_lowers_to_core_implies_in_every_position() {
    let src = r#"
metamodel M { entity T { x: Int  y: Int } }
rule direct on M {
  summary "s"
  docs "d"
  invariant { for t: T assert t.x > 0 implies t.y > 0 }
}
rule nested on M {
  summary "s"
  docs "d"
  invariant { assert forall t: T where (t.x > 0 implies t.y > 0) }
}
rule chained on M {
  summary "s"
  docs "d"
  invariant { for t: T assert t.x > 0 implies t.y > 0 implies t.y > 1 }
}
"#;
    let file = parse_file("l.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let lower = |name: &str| {
        let rule = file
            .declarations
            .iter()
            .find_map(|d| match d {
                Declaration::Rule(r) if r.name.as_dotted() == name => Some(r),
                _ => None,
            })
            .unwrap();
        lower_rule(&env, rule, &HashMap::new()).unwrap().formula()
    };
    let atom = |left: CoreTerm, op: CoreCmpOp, n: i64| CoreFormula::Cmp {
        op,
        left,
        right: CoreTerm::Literal(siv_ir::ir::CoreLit::Int(n)),
    };
    let attr = |f: &str| CoreTerm::Attr {
        var: "t".into(),
        field: f.into(),
    };
    let forall_t = |body: CoreFormula| CoreFormula::Forall {
        var: "t".into(),
        ty: "M.T".into(),
        body: Box::new(body),
    };
    let x_pos = || atom(attr("x"), CoreCmpOp::Gt, 0);
    let y_pos = || atom(attr("y"), CoreCmpOp::Gt, 0);
    let y_gt1 = || atom(attr("y"), CoreCmpOp::Gt, 1);

    let direct = forall_t(CoreFormula::Implies(Box::new(x_pos()), Box::new(y_pos())));
    assert_eq!(lower("direct"), direct);
    assert_eq!(lower("nested"), direct);
    assert_eq!(
        lower("chained"),
        forall_t(CoreFormula::Implies(
            Box::new(x_pos()),
            Box::new(CoreFormula::Implies(Box::new(y_pos()), Box::new(y_gt1())))
        ))
    );
}

#[test]
fn predicate_recursion_through_implies_is_still_detected() {
    let src = r#"
metamodel M { entity N { name: String } relation N.next(N) }
predicate p(x: N) = exists y: N where (x.next(y) implies p(y))
"#;
    assert_has(&type_error(src), &["recursive predicate 'p'"]);
}

#[test]
fn implies_is_rejected_in_binder_and_exception_filters() {
    let src = r#"
metamodel M { entity T { name: String  tier: String } }
binder b {
  bind x: src.Thing where name == "a" implies tier == "b" as M.T
}
"#;
    assert_has(&type_error(src), &["'implies' is not supported in binder"]);
}

// ---------------------------------------------------------------------------
// Binder / exception filter language
// ---------------------------------------------------------------------------

const FILTER_MM: &str = r#"
metamodel M {
  enum Status { Active, Pending }
  entity T { name: String  tier?: String  n?: Int  m?: Int  s?: Status }
  entity U { n: Int }
  relation T.link(T)
}
"#;

fn bind_filter(filter: &str) -> String {
    format!("{FILTER_MM}binder b {{\n  bind x: src.Thing where {filter} as M.T\n}}\n")
}

fn override_filter(filter: &str) -> String {
    format!(
        "{FILTER_MM}binder b {{\n  bind x: src.Thing as M.T\n  override b.x {{\n    exclude where {filter}\n    because \"r\"\n  }}\n}}\n"
    )
}

#[test]
fn binder_filters_reject_every_construct_the_evaluator_cannot_run() {
    // (filter, fragments of the diagnostic)
    let cases: &[(&str, &[&str])] = &[
        (
            "exists u: U where u.n > 0",
            &[
                "'exists' quantifier is not supported in binder or exception filters",
                "only support attribute comparisons",
            ],
        ),
        (
            "forall u: U where u.n > 0",
            &["'forall' quantifier is not supported in binder or exception filters"],
        ),
        (
            "not exists u: U where u.n > 0",
            &["'exists' quantifier is not supported in binder or exception filters"],
        ),
        (
            "count(u: U) == 0",
            &["'count' is not supported in binder or exception filters"],
        ),
        (
            "n < count(u: U where u.n > 0)",
            &["'count' is not supported in binder or exception filters"],
        ),
        (
            "sum(u.n for u: U) == 0",
            &["'sum' aggregate is not supported in binder or exception filters"],
        ),
        (
            "max(u.n for u: U) > 1",
            &["'max' aggregate is not supported in binder or exception filters"],
        ),
        (
            "acyclic(link)",
            &["'acyclic' is not supported in binder or exception filters"],
        ),
        (
            "x.link(x)",
            &["relation atom 'x.link(..)' is not supported in binder or exception filters"],
        ),
        (
            "x.reaches(x)",
            &["'reaches' is not supported in binder or exception filters"],
        ),
        (
            "some_predicate(x)",
            &[
                "predicate call 'some_predicate(..)' is not supported in binder or exception filters",
            ],
        ),
        ("n in []", &["empty list literal is not allowed"]),
        (
            "n in m",
            &["right-hand side of 'in' must be a list literal"],
        ),
        (
            "n == [1, 2]",
            &["a list literal is only valid as the right-hand side of 'in'"],
        ),
        (
            "name",
            &["attribute 'name' used as a condition", "name == true"],
        ),
        (
            "n > 0 implies m > 0",
            &[
                "'implies' is not supported in binder or exception filters",
                "not A or B",
            ],
        ),
        (
            "(n > 0) > 1",
            &["a boolean expression cannot be an operand of '<'"],
        ),
        (
            "has(x.n) + 1 == 2",
            &["a boolean expression cannot be an operand of"],
        ),
    ];
    for (filter, needles) in cases {
        for src in [bind_filter(filter), override_filter(filter)] {
            let err = type_error(&src);
            assert_has(&err, needles);
            assert!(err.contains("t.siv:"), "diagnostic carries a span: {err}");
        }
    }
}

#[test]
fn binder_filters_still_accept_everything_the_evaluator_supports() {
    for filter in [
        r#"name == "a""#,
        r#"name != "a" and tier == "b""#,
        r#"name in ["a", "b"] or not (tier == "c")"#,
        "n > 1 and n <= 10",
        "1 < n < 10",
        "n + 1 == m",
        "n - m == 2",
        "2 * n >= m",
        "n in [1, 2, 3]",
        "has(x.n)",
        "not has(x.n)",
        "has(x.n) == false",
        "has(x.n) != true",
        "(n > 1) == (m > 1)",
        "(has(x.n) and has(x.m)) == true",
        "true",
        "s == Status.Active",
        "s in [Status.Active, Status.Pending]",
    ] {
        for src in [bind_filter(filter), override_filter(filter)] {
            check(&[("t.siv", &src)])
                .unwrap_or_else(|e| panic!("`{filter}` should be accepted: {e}\n{src}"));
        }
    }
}

#[test]
fn filter_shape_errors_is_the_single_source_of_truth_for_the_filter_language() {
    let expr = |filter: &str| {
        let file = parse_file("t.siv", &bind_filter(filter)).unwrap();
        let Declaration::Binder(b) = &file.declarations[1] else {
            panic!("binder");
        };
        let siv_ir::ast::BinderItem::Bind(bi) = &b.items[0] else {
            panic!("bind");
        };
        bi.filter.clone().unwrap()
    };
    assert!(siv_lang::filter_shape_errors(&expr("has(x.n) == false")).is_empty());
    assert_eq!(
        siv_lang::filter_shape_errors(&expr("(exists u: U where u.n > 0) or count(u: U) == 0"))
            .len(),
        2,
        "every offending construct is reported"
    );
}

// ---------------------------------------------------------------------------
// Duplicate declarations (M-LANG-7)
// ---------------------------------------------------------------------------

const BASE_MM: &str = "metamodel M { entity T { x: Int } }\n";

fn rule_with_params(params: &str) -> String {
    format!(
        "{BASE_MM}rule r({params}) on M {{ summary \"s\" docs \"d\" invariant {{ for t: T assert t.x > 0 }} }}\n"
    )
}

#[test]
fn duplicate_rule_params_point_at_the_second_and_name_the_first() {
    let src = rule_with_params("n: Int = 1, n: Int = 2");
    let err = type_error(&src);
    // Both `n` params are on line 2; the error is at the second one (col 20), first at col 8.
    assert_has(
        &err,
        &[
            "t.siv:2:20",
            "duplicate parameter 'n' in rule 'r'",
            "t.siv:2:8",
        ],
    );
}

#[test]
fn duplicate_predicate_params_name_the_first() {
    let src = format!("{BASE_MM}predicate p(a: T, a: T) = true\n");
    assert_has(
        &type_error(&src),
        &["duplicate parameter 'a' in predicate 'p'", "t.siv:2:13"],
    );
}

#[test]
fn param_and_for_variable_with_the_same_name_clash() {
    let src = format!(
        "{BASE_MM}rule r(t: Int) on M {{ summary \"s\" docs \"d\" invariant {{ for t: T assert t > 0 }} }}\n"
    );
    assert_has(&type_error(&src), &["duplicate variable 't' in invariant"]);
    let dup_for = format!(
        "{BASE_MM}rule r on M {{ summary \"s\" docs \"d\" invariant {{ for t: T, t: T assert true }} }}\n"
    );
    assert_has(
        &type_error(&dup_for),
        &["duplicate variable 't' in invariant of rule 'r'"],
    );
}

#[test]
fn duplicate_bound_variable_in_one_quantifier() {
    let src = format!(
        "{BASE_MM}rule r on M {{ summary \"s\" docs \"d\" invariant {{ assert exists a: T, a: T where a.x > 0 }} }}\n"
    );
    assert_has(
        &type_error(&src),
        &[
            "duplicate bound variable 'a' in quantifier",
            "first declared at t.siv:2:",
        ],
    );
    // Shadowing across *nested* quantifiers stays legal (lowering alpha-renames).
    let nested = format!(
        "{BASE_MM}rule r on M {{ summary \"s\" docs \"d\" invariant {{ assert exists a: T where exists a: T where a.x > 0 }} }}\n"
    );
    check(&[("n.siv", &nested)]).expect("nested shadowing is allowed");
}

#[test]
fn duplicate_rule_and_predicate_names_across_files() {
    let rule = |name: &str| {
        format!(
            "rule {name} on M {{ summary \"s\" docs \"d\" invariant {{ for t: T assert t.x > 0 }} }}\n"
        )
    };
    let err = check(&[
        ("a.siv", &format!("{BASE_MM}{}", rule("pkg.r"))),
        ("b.siv", &rule("pkg.r")),
    ])
    .unwrap_err()
    .to_string();
    assert_has(&err, &["b.siv:1:1", "duplicate rule 'pkg.r'", "a.siv:2:1"]);

    // An opaque rule shares the rule namespace.
    let opaque = "opaque rule pkg.r on M { summary \"s\" reason \"r\" docs \"d\" }\n";
    let err = check(&[
        ("a.siv", &format!("{BASE_MM}{}", rule("pkg.r"))),
        ("b.siv", opaque),
    ])
    .unwrap_err()
    .to_string();
    assert_has(&err, &["b.siv:1:1", "duplicate rule 'pkg.r'", "a.siv:2:1"]);

    let pred = "predicate p(t: T) = true\n";
    let err = check(&[("a.siv", &format!("{BASE_MM}{pred}")), ("b.siv", pred)])
        .unwrap_err()
        .to_string();
    assert_has(&err, &["b.siv:1:1", "duplicate predicate 'p'", "a.siv:2:1"]);
}

#[test]
fn duplicate_metamodel_names_across_files() {
    let err = check(&[("a.siv", BASE_MM), ("b.siv", BASE_MM)])
        .unwrap_err()
        .to_string();
    assert_has(&err, &["b.siv:1:1", "duplicate metamodel 'M'", "a.siv:1:1"]);
}

#[test]
fn duplicate_ruleset_binder_scenario_and_exceptions_names() {
    let ruleset = "ruleset rs { }\n";
    let err = check(&[("a.siv", ruleset), ("b.siv", ruleset)])
        .unwrap_err()
        .to_string();
    assert_has(&err, &["b.siv:1:1", "duplicate ruleset 'rs'", "a.siv:1:1"]);

    let binder = "binder b { }\n";
    let err = check(&[("a.siv", binder), ("b.siv", binder)])
        .unwrap_err()
        .to_string();
    assert_has(&err, &["b.siv:1:1", "duplicate binder 'b'", "a.siv:1:1"]);

    let exceptions = "exceptions e { }\n";
    let err = check(&[("a.siv", exceptions), ("b.siv", exceptions)])
        .unwrap_err()
        .to_string();
    assert_has(
        &err,
        &["b.siv:1:1", "duplicate exceptions block 'e'", "a.siv:1:1"],
    );

    let scenario = "scenario s on M expect pass { }\n";
    let err = check(&[
        ("a.siv", &format!("{BASE_MM}{scenario}")),
        ("b.siv", scenario),
    ])
    .unwrap_err()
    .to_string();
    assert_has(&err, &["b.siv:1:1", "duplicate scenario 's'", "a.siv:2:1"]);

    // The same name in *different* kinds is fine (the spec itself uses `acme_billing` thrice).
    check(&[("ok.siv", "ruleset x { }\nbinder x { }\nexceptions x { }\n")])
        .expect("names are unique per kind, not globally");
}

#[test]
fn duplicate_use_in_a_ruleset() {
    let src = format!(
        "{}ruleset rs {{\n  use r(n: 1)\n  use r(n: 2)\n}}\n",
        rule_with_params("n: Int = 0")
    );
    assert_has(
        &type_error(&src),
        &[
            "t.siv:5:3",
            "duplicate 'use r' in ruleset 'rs'",
            "t.siv:4:3",
        ],
    );
}

#[test]
fn type_names_share_one_namespace_per_metamodel() {
    // entity after subset
    let src =
        "metamodel M {\n  entity Base { x: Int }\n  subset T of Base\n  entity T { y: Int }\n}\n";
    assert_has(
        &type_error(src),
        &[
            "t.siv:4:3",
            "duplicate entity 'T' in metamodel 'M'",
            "already declared as subset at t.siv:3:3",
        ],
    );
    // subset after entity
    let src =
        "metamodel M {\n  entity Base { x: Int }\n  entity T { y: Int }\n  subset T of Base\n}\n";
    assert_has(
        &type_error(src),
        &[
            "t.siv:4:3",
            "duplicate subset 'T'",
            "already declared as entity at t.siv:3:3",
        ],
    );
    // enum vs entity, in both orders
    let src = "metamodel M {\n  enum T { A }\n  entity T { y: Int }\n}\n";
    assert_has(
        &type_error(src),
        &[
            "t.siv:3:3",
            "duplicate entity 'T'",
            "already declared as enum at t.siv:2:3",
        ],
    );
    let src = "metamodel M {\n  entity T { y: Int }\n  enum T { A }\n}\n";
    assert_has(
        &type_error(src),
        &[
            "t.siv:3:3",
            "duplicate enum 'T'",
            "already declared as entity at t.siv:2:3",
        ],
    );
    // same kind twice
    let src = "metamodel M {\n  entity T { y: Int }\n  entity T { y: Int }\n}\n";
    assert_has(
        &type_error(src),
        &[
            "t.siv:3:3",
            "duplicate entity 'T'",
            "already declared as entity at t.siv:2:3",
        ],
    );
}

#[test]
fn duplicate_relations_in_a_metamodel() {
    let src = "metamodel M {\n  entity A { x: Int }\n  entity B { x: Int }\n  relation A.link(B)\n  relation A.link(B)\n}\n";
    assert_has(
        &type_error(src),
        &["t.siv:5:3", "duplicate relation 'M.A.link'", "t.siv:4:3"],
    );
    // Even with a different target the receiver/name pair would be ambiguous at every call.
    let src = "metamodel M {\n  entity A { x: Int }\n  entity B { x: Int }\n  relation A.link(A)\n  relation A.link(B)\n}\n";
    assert_has(&type_error(src), &["duplicate relation 'M.A.link'"]);
    // Same relation name on different receivers is fine.
    let ok = "metamodel M {\n  entity A { x: Int }\n  entity B { x: Int }\n  relation A.link(B)\n  relation B.link(A)\n}\n";
    check(&[("ok.siv", ok)]).expect("distinct receivers");
}

#[test]
fn duplicate_entity_fields_and_enum_variants_point_at_the_second() {
    let src = "metamodel M {\n  entity T {\n    a: Int\n    a: String\n  }\n}\n";
    assert_has(
        &type_error(src),
        &[
            "t.siv:4:5",
            "duplicate field 'a' on entity 'T'",
            "t.siv:3:5",
        ],
    );
    let src = "metamodel M {\n  enum E { A, B,\n    A }\n}\n";
    assert_has(
        &type_error(src),
        &[
            "t.siv:3:5",
            "duplicate variant 'A' in enum 'E'",
            "t.siv:2:12",
        ],
    );
}

#[test]
fn duplicate_scenario_instance_fields() {
    let src = format!("{BASE_MM}scenario s on M expect pass {{\n  T a {{ x: 1, x: 2 }}\n}}\n");
    assert_has(
        &type_error(&src),
        &["duplicate field 'x' in instance 'a' of scenario 's'"],
    );
}

// ---------------------------------------------------------------------------
// Statically checked composition (M-LANG-6)
// ---------------------------------------------------------------------------

const COMPOSITION_MM: &str = r#"
metamodel DataModel {
  enum Lifecycle { Active, Expired }
  entity Table { name: String  state: Lifecycle  size?: Int }
  entity Operation { name: String }
  subset DataRecord of Table
  relation Operation.deletes(DataRecord)
}
rule data.no_delete(limit: Int = 10) on DataModel {
  summary "s"
  docs "d"
  invariant { for op: Operation, rec: DataRecord forbid op.deletes(rec) }
}
rule data.tables on DataModel {
  summary "s"
  docs "d"
  invariant { for t: Table assert t.name != "" }
}
opaque rule data.opaque on DataModel { summary "s" reason "r" docs "d" }
"#;

const COMPOSITION_BINDER: &str = r#"
binder app {
  bind pdfs: storage.Object where prefix == "pdf/" as DataModel.DataRecord
  bind logs: storage.Object where prefix == "log/" as DataModel.DataRecord
  bind ops: storage.Op as DataModel.Operation
}
"#;

fn composition(exceptions: &str) -> Result<(), LangError> {
    check(&[
        ("mm.siv", COMPOSITION_MM),
        ("binder.siv", COMPOSITION_BINDER),
        ("exc.siv", exceptions),
    ])
}

fn composition_error(exceptions: &str) -> String {
    composition(exceptions)
        .expect_err("expected the exception to be rejected")
        .to_string()
}

#[test]
fn exceptions_accept_every_supported_way_to_name_a_binding() {
    for target in [
        "for pdfs",                                     // bare label
        "for app.pdfs",                                 // qualified name
        r#"for storage.Object where prefix == "pdf/""#, // source type + exact filter
    ] {
        composition(&format!(
            "exceptions app {{ except data.no_delete {target} when state == Lifecycle.Expired because \"x\" }}"
        ))
        .unwrap_or_else(|e| panic!("`{target}` should be accepted: {e}"));
    }
    // An unfiltered binding can be addressed by its source type (`storage.Op` binds Operation,
    // which is the rule's `op` variable).
    composition("exceptions app { except data.no_delete for storage.Op because \"x\" }")
        .expect("unfiltered binding addressed by source type");
}

#[test]
fn exception_on_unknown_rule_is_rejected() {
    assert_has(
        &composition_error("exceptions app { except data.nope for pdfs because \"x\" }"),
        &["exception references unknown rule 'data.nope'"],
    );
}

#[test]
fn exception_on_opaque_rule_is_rejected() {
    assert_has(
        &composition_error("exceptions app { except data.opaque for pdfs because \"x\" }"),
        &["exc.siv:1:", "exception targets opaque rule 'data.opaque'"],
    );
}

#[test]
fn exception_on_unknown_binding_is_rejected_with_the_known_names() {
    let err = composition_error("exceptions app { except data.no_delete for nope because \"x\" }");
    assert_has(
        &err,
        &[
            "does not match any binding",
            "'nope'",
            "named bindings: app.logs, app.ops, app.pdfs",
        ],
    );
    // A `where` filter must equal the binding's filter exactly (no fallback to `logs`).
    let err = composition_error(
        "exceptions app { except data.no_delete for storage.Object where prefix == \"tmp/\" because \"x\" }",
    );
    assert_has(
        &err,
        &["with a `where` filter", "does not match any binding"],
    );
}

#[test]
fn exception_binding_must_match_a_quantified_variable_of_the_rule() {
    // `storage.Op` binds Operation; `data.tables` only quantifies over Table.
    let err = composition_error("exceptions app { except data.tables for ops because \"x\" }");
    assert_has(
        &err,
        &[
            "does not match any quantified variable of 'data.tables'",
            "t: DataModel.Table",
        ],
    );
}

#[test]
fn exception_when_is_typechecked_in_the_scope_of_the_excepted_object() {
    let when = |g: &str| {
        format!("exceptions app {{ except data.no_delete for pdfs when {g} because \"x\" }}")
    };

    // bare field names and explicit `rec.field` both resolve against the bound type
    composition(&when(
        "state == Lifecycle.Expired and has(rec.size) and size > 3",
    ))
    .expect("bare fields");
    composition(&when("rec.state == Lifecycle.Expired")).expect("qualified field");

    assert_has(
        &composition_error(&when("nope == 1")),
        &["unknown variable 'nope'"],
    );
    assert_has(
        &composition_error(&when("state == Lifecycle.Gone")),
        &["no variant 'Gone'"],
    );
    assert_has(&composition_error(&when("state == 3")), &["cannot compare"]);
    assert_has(
        &composition_error(&when("size > 0")),
        &["explicit has(rec.size)"],
    );
    assert_has(
        &composition_error(&when("1 + 1")),
        &["exception 'when' guard must be Bool, found Int"],
    );
    // Rule parameters are not part of the exception scope (the merger lowers with none).
    assert_has(
        &composition_error(&when("has(rec.size) and size > limit")),
        &["unknown variable 'limit'"],
    );
}

#[test]
fn exception_when_accepts_implies_and_qualifies_bare_fields_on_both_sides() {
    composition(
        "exceptions app { except data.no_delete for pdfs when has(rec.size) and (size > 1 implies size > 0) because \"x\" }",
    )
    .expect("`implies` in an exception `when` guard is supported");
    assert_has(
        &composition_error(
            "exceptions app { except data.no_delete for pdfs when has(rec.size) and (size > 1 implies nope > 0) because \"x\" }",
        ),
        &["nope"],
    );
}

#[test]
fn ruleset_use_arguments_are_checked() {
    let rs = |use_line: &str| format!("ruleset rs {{ {use_line} }}");
    let check_rs = |use_line: &str| {
        check(&[("mm.siv", COMPOSITION_MM), ("rs.siv", &rs(use_line))])
            .expect_err("expected the `use` to be rejected")
            .to_string()
    };
    check(&[
        ("mm.siv", COMPOSITION_MM),
        ("rs.siv", &rs("use data.no_delete(limit: 5)")),
    ])
    .expect("valid use");
    assert_has(&check_rs("use data.nope"), &["unknown rule 'data.nope'"]);
    assert_has(
        &check_rs("use data.no_delete(max: 5)"),
        &["rule 'data.no_delete' has no parameter 'max'"],
    );
    assert_has(
        &check_rs(r#"use data.no_delete(limit: "five")"#),
        &[
            "argument 'limit' of rule 'data.no_delete' is invalid",
            "expected literal of type Int, found String",
        ],
    );
    assert_has(
        &check_rs("use data.no_delete(limit: 1, limit: 2)"),
        &["duplicate argument 'limit' for rule 'data.no_delete'"],
    );
    // Required parameter without default:
    let mm = COMPOSITION_MM.replace("limit: Int = 10", "limit: Int");
    let err = check(&[("mm.siv", &mm), ("rs.siv", &rs("use data.no_delete"))])
        .unwrap_err()
        .to_string();
    assert_has(&err, &["missing required parameter 'limit'"]);
}

// ---------------------------------------------------------------------------
// Diagnostics (B-LANG-1)
// ---------------------------------------------------------------------------

#[test]
fn undeclared_variable_is_not_reported_as_an_unknown_enum() {
    let src = |body: &str| {
        format!(
            "metamodel M {{ entity T {{ x: Int }} relation T.next(T) }}\n\
             rule r on M {{ summary \"s\" docs \"d\" invariant {{ for tbl: T {body} }} }}\n"
        )
    };
    let err = type_error(&src("assert m.x > 0"));
    assert_has(&err, &["unknown variable 'm'"]);
    assert!(!err.contains("unknown enum"), "got: {err}");

    // did-you-mean against in-scope variables
    assert_has(
        &type_error(&src("assert tbl2.x > 0")),
        &["unknown variable 'tbl2'; did you mean 'tbl'?"],
    );
    assert_has(
        &type_error(&src("assert tbll")),
        &["unknown variable 'tbll'; did you mean 'tbl'?"],
    );
    assert_has(
        &type_error(&src("assert has(tb.x)")),
        &["unknown variable 'tb'; did you mean 'tbl'?"],
    );
    assert_has(
        &type_error(&src("assert zz.next(tbl)")),
        &["unknown variable 'zz'"],
    );
    // no suggestion when nothing is close
    let far = type_error(&src("assert far_away.x > 0"));
    assert_has(&far, &["unknown variable 'far_away'"]);
    assert!(!far.contains("did you mean"), "got: {far}");
}

#[test]
fn real_enum_references_keep_enum_specific_errors() {
    let src = "metamodel M { enum E { A } entity T { e: E } }\n\
               rule r on M { summary \"s\" docs \"d\" invariant { for t: T assert t.e == E.B } }\n";
    assert_has(&type_error(src), &["no variant 'B'"]);
}

#[test]
fn entity_typed_field_is_explained_not_reported_as_unknown_enum() {
    let src =
        "metamodel M {\n  entity Column { name: String }\n  entity Table { primary: Column }\n}\n";
    let err = type_error(src);
    assert_has(
        &err,
        &[
            "t.siv:3:",
            "field 'primary' of entity 'Table' has entity type 'Column'",
            "entity-typed fields are not supported",
            "relation Table.primary(Column)",
        ],
    );
    assert!(!err.contains("unknown enum"), "got: {err}");

    // subsets and qualified references are entity types too
    let src = "metamodel M {\n  entity Base { x: Int }\n  subset Sub of Base\n  entity T { a: Sub  b: M.Base }\n}\n";
    let err = type_error(src);
    assert_has(&err, &["entity type 'Sub'", "entity type 'M.Base'"]);
}

#[test]
fn unknown_field_type_is_reported_as_a_type_problem() {
    let src = "metamodel M { entity T { a: Missing } }\n";
    assert_has(
        &type_error(src),
        &[
            "field 'a' of entity 'T' has unknown type 'Missing'",
            "or an enum",
        ],
    );
    // qualified references keep the resolver's precise message
    let src = "metamodel M { entity T { a: Nope.E } }\n";
    assert_has(&type_error(src), &["unknown metamodel 'Nope'"]);
}

#[test]
fn spec_implies_example_typechecks_and_lowers() {
    let src = r#"
metamodel DataModel {
  enum DeletePolicy { Soft, Physical }
  entity Table {
    name: String
    schema: String
    delete_policy: DeletePolicy
  }
}

rule data.physical_delete_requires_archive on DataModel {
  summary "Tables that are physically deleted must live in the archive schema"
  docs "./rules/physical_delete_requires_archive.md"

  invariant {
    assert forall t: Table
      where (t.delete_policy == DeletePolicy.Physical implies t.schema == "archive")
  }
}
"#;
    let file = parse_file("spec.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let lowered = lower_rule(&env, first_rule(&file), &HashMap::new())
        .unwrap()
        .formula();
    let CoreFormula::Forall { body, .. } = lowered else {
        panic!("expected forall, got {lowered:?}");
    };
    assert!(matches!(*body, CoreFormula::Implies(..)), "got {body:?}");
}

// ---------------------------------------------------------------------------
// Exception guards over a binding with several target types
// ---------------------------------------------------------------------------

const MULTI_TARGET_MM: &str = r#"
metamodel M {
  entity A { name: String }
  entity B { n: Int }
  relation B.peer(B)
}
predicate eligible(b: B) = b.n > 1
rule m.bs on M {
  summary "s"
  docs "d"
  invariant { for b: B assert b.n >= 0 }
}
"#;

fn multi_target(targets: &str, guard: &str) -> Result<(), LangError> {
    let binder = format!("binder app {{\n  bind objs: raw.Obj as {targets}\n}}\n");
    let exc = format!("exceptions app {{ except m.bs for objs when {guard} because \"x\" }}\n");
    check(&[
        ("mm.siv", MULTI_TARGET_MM),
        ("binder.siv", &binder),
        ("exc.siv", &exc),
    ])
}

/// The excepted variable has every type of its binding's targets: predicate arguments and
/// relation receivers/arguments are checked against all of them, so the result does not depend
/// on the order the binding lists its targets in.
#[test]
fn exception_guards_honor_every_target_type_whatever_the_order() {
    for targets in ["M.A, M.B", "M.B, M.A"] {
        for guard in [
            "n > 0 and eligible(b)",
            "exists o: B where b.peer(o)",
            "exists o: B where o.peer(b)",
        ] {
            multi_target(targets, guard)
                .unwrap_or_else(|e| panic!("`{guard}` with targets {targets}: {e}"));
        }
    }
}

#[test]
fn exception_guards_still_reject_arguments_no_target_type_fits() {
    let src_mm = MULTI_TARGET_MM
        .replace(
            "  relation B.peer(B)\n",
            "  relation B.peer(B)\n  entity C { n: Int }\n",
        )
        .replace(
            "predicate eligible(b: B) = b.n > 1",
            "predicate eligible(b: B) = b.n > 1\npredicate only_c(c: C) = c.n > 1",
        );
    let binder = "binder app {\n  bind objs: raw.Obj as M.A, M.B\n}\n";
    let exc = "exceptions app { except m.bs for objs when only_c(b) because \"x\" }\n";
    let err = check(&[
        ("mm.siv", &src_mm),
        ("binder.siv", binder),
        ("exc.siv", exc),
    ])
    .expect_err("a C parameter must not accept an A/B variable")
    .to_string();
    assert_has(&err, &["only_c", "expects 'M.C'"]);
}

#[test]
fn allow_baseline_is_optional_rule_author_metadata() {
    let src = r#"
        metamodel M { entity T { n: Int } }
        rule ordinary on M { summary "s" docs "d" invariant { for x: T assert x.n > 0 } }
        prohibition rule ban on M { allow baseline summary "s" docs "d" invariant { for x: T } }
        opaque rule external on M { summary "s" docs "d" reason "r" allow baseline }
    "#;
    let file = parse_file("policy.siv", src).unwrap();
    let env = typecheck_files(&[file]).unwrap();
    assert!(!env.rules["ordinary"].allow_baseline);
    assert!(env.rules["ban"].allow_baseline);
    assert!(env.rules["external"].allow_baseline);
    for duplicate in [
        src.replacen("allow baseline", "allow baseline allow baseline", 1),
        src.replace("allow baseline }", "allow baseline allow baseline }"),
    ] {
        let err = parse_file("duplicate.siv", &duplicate)
            .unwrap_err()
            .to_string();
        assert_has(&err, &["duplicate 'allow baseline'"]);
    }
    assert!(parse_file("consumer.siv", "ruleset p { use ordinary allow baseline }").is_err());
}
