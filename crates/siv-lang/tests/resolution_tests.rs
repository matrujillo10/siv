//! One name-resolution pass: regression tests for the cases where the typechecker, lowering and
//! the merger used to resolve names with different rules (audit M-LANG-2, M-LANG-3, M-LANG-8,
//! M-LANG-9). Each test pins what the typechecker resolved and what lowering consumed.

use siv_ir::ast::{Declaration, RuleDecl, SivFile};
use siv_ir::ir::{CoreFormula, CoreLit, CoreTerm};
use siv_lang::{LangError, TypeEnv, lower_rule, parse_file, typecheck_files};
use std::collections::HashMap;

fn parse(src: &str) -> SivFile {
    parse_file("t.siv", src).unwrap_or_else(|e| panic!("{e}"))
}

fn typecheck(src: &str) -> Result<(SivFile, TypeEnv), LangError> {
    let file = parse(src);
    let env = typecheck_files(std::slice::from_ref(&file))?;
    Ok((file, env))
}

fn type_error(src: &str) -> String {
    match typecheck(src) {
        Ok(_) => panic!("expected a type error for:\n{src}"),
        Err(e) => e.to_string(),
    }
}

fn rule<'a>(file: &'a SivFile, name: &str) -> &'a RuleDecl {
    file.declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Rule(r) if r.name.as_dotted() == name => Some(r),
            _ => None,
        })
        .unwrap_or_else(|| panic!("rule {name}"))
}

fn lowered(file: &SivFile, env: &TypeEnv, name: &str) -> String {
    lower_rule(env, rule(file, name), &HashMap::new())
        .unwrap_or_else(|e| panic!("{e}"))
        .formula()
        .to_string()
}

fn assert_has(err: &str, needles: &[&str]) {
    for n in needles {
        assert!(err.contains(n), "expected `{n}` in error:\n{err}");
    }
}

// --- M-LANG-2: predicates are resolved in the caller's scope -------------------------------

const TWO_NODES: &str = r#"
metamodel A { entity Node { n: Int } }
metamodel B { entity Node { n: Int } }
predicate pos(x: Node) = x.n > 0
"#;

#[test]
fn predicate_over_a_homonymous_type_resolves_in_each_callers_metamodel() {
    let src = format!(
        r#"{TWO_NODES}
rule r.a on A {{ summary "s" docs "d" invariant {{ for n: Node assert pos(n) }} }}
rule r.b on B {{ summary "s" docs "d" invariant {{ for n: Node assert pos(n) }} }}
"#
    );
    let (file, env) = typecheck(&src).expect("each use is unambiguous in its own scope");
    assert_eq!(lowered(&file, &env, "r.a"), "forall n: A.Node. (n.n > 0)");
    assert_eq!(lowered(&file, &env, "r.b"), "forall n: B.Node. (n.n > 0)");
}

#[test]
fn ambiguity_in_a_predicate_is_reported_at_the_use_that_causes_it() {
    let src = format!(
        r#"{TWO_NODES}
rule r.both on A, B {{ summary "s" docs "d" invariant {{ for n: A.Node assert pos(n) }} }}
"#
    );
    let err = type_error(&src);
    assert_has(
        &err,
        &["ambiguous type 'Node'", "in predicate 'pos' called at"],
    );
}

#[test]
fn a_predicate_is_not_judged_in_a_scope_it_is_never_used_in() {
    // Never called: ambiguous over all metamodels, but fine inside either of them.
    let (_, env) = typecheck(TWO_NODES).expect("an unused predicate that fits one metamodel");
    assert!(env.predicates.contains_key("pos"));
    // Never called and wrong everywhere: still reported.
    let err = type_error(
        r#"
metamodel A { entity Node { n: Int } }
predicate broken(x: Node) = x.missing > 0
"#,
    );
    assert_has(&err, &["no field 'missing'"]);
}

#[test]
fn predicate_inlined_into_a_nested_scope_keeps_declared_param_types() {
    // `has_next` is called with a `Dmz`; its parameter is typed `Host` as declared, so the
    // relation inside it resolves the same way for the checker and for the lowered formula.
    let (file, env) = typecheck(
        r#"
metamodel M {
  entity Host { port: Int }
  subset Dmz of Host
  relation Host.next(Host)
  relation Dmz.next(Host)
}
predicate has_next(h: Host) = exists o: Host where h.next(o)
rule r.x on M { summary "s" docs "d" invariant { for d: Dmz assert has_next(d) } }
"#,
    )
    .unwrap();
    assert_eq!(
        lowered(&file, &env, "r.x"),
        "forall d: M.Dmz. exists o: M.Host. M.Host.next(d, o)"
    );
}

// --- M-LANG-3: a qualifier disambiguates within `on`, it does not widen it ------------------

const SCOPED: &str = r#"
metamodel A { enum S { X, Y } entity Node { n: Int s: S } relation Node.r(Node) }
metamodel B { enum S { X, Y } entity Node { n: Int s: S } relation Node.r(Node) }
"#;

#[test]
fn qualified_names_outside_the_on_list_are_rejected() {
    for (what, body, needle) in [
        (
            "for variable",
            "for n: A.Node assert n.n > 0",
            "metamodel 'A' is not in scope here",
        ),
        (
            "quantifier",
            "for n: Node assert exists m: A.Node where m.n > 0",
            "metamodel 'A' is not in scope here",
        ),
        (
            "count",
            "assert count(m: A.Node) > 0",
            "metamodel 'A' is not in scope here",
        ),
        (
            "enum literal",
            "for n: Node assert n.s == A.S.X",
            "metamodel 'A' is not in scope here",
        ),
        (
            "avoiding",
            "for n: Node, m: Node assert not n.reaches(m, via: r, avoiding: A.Node)",
            "metamodel 'A' is not in scope here",
        ),
    ] {
        let src = format!(
            r#"{SCOPED}
rule r.x on B {{ summary "s" docs "d" invariant {{ {body} }} }}
"#
        );
        let err = type_error(&src);
        assert!(err.contains(needle), "{what}: {err}");
        assert!(err.contains("`on`"), "{what}: {err}");
    }
}

#[test]
fn a_qualifier_naming_an_active_metamodel_still_disambiguates() {
    let src = format!(
        r#"{SCOPED}
rule r.x on A, B {{
  summary "s" docs "d"
  invariant {{ for a: A.Node, b: B.Node assert a.s == A.S.X and b.s == B.S.Y }}
}}
"#
    );
    let (file, env) = typecheck(&src).unwrap();
    assert_eq!(
        lowered(&file, &env, "r.x"),
        "forall a: A.Node. forall b: B.Node. ((a.s == A.S.X) and (b.s == B.S.Y))"
    );
    // The unqualified spelling is ambiguous across the two active metamodels.
    let src = format!(
        r#"{SCOPED}
rule r.x on A, B {{ summary "s" docs "d" invariant {{ for a: A.Node assert a.s == S.X }} }}
"#
    );
    assert_has(&type_error(&src), &["ambiguous enum 'S'"]);
}

#[test]
fn a_metamodel_may_still_name_other_metamodels_in_its_own_declarations() {
    // Declarations are not scoped by an `on` list: a relation may target another layer.
    typecheck(
        r#"
metamodel A { entity Node { n: Int } }
metamodel B { entity Dep { n: Int } relation Dep.uses(A.Node) }
"#,
    )
    .expect("qualified relation target in a metamodel declaration");
}

// --- M-LANG-8: relation identity and specificity --------------------------------------------

#[test]
fn relations_are_keyed_by_their_receivers_canonical_name() {
    let (file, env) = typecheck(
        r#"
metamodel A { entity Node { n: Int } }
metamodel B { entity Node { n: Int } }
metamodel M {
  relation A.Node.r(A.Node)
  relation B.Node.r(B.Node)
}
rule r.a on M, A { summary "s" docs "d" invariant { for x: Node, y: Node assert x.r(y) } }
rule r.b on M, B { summary "s" docs "d" invariant { for x: Node, y: Node assert x.r(y) } }
"#,
    )
    .expect("two relations named r on different receivers do not collide");
    let canonicals: Vec<&str> = env.metamodels["M"]
        .relations
        .iter()
        .map(|r| r.canonical.as_str())
        .collect();
    assert_eq!(canonicals, ["A.Node.r", "B.Node.r"]);
    assert_eq!(
        lowered(&file, &env, "r.a"),
        "forall x: A.Node. forall y: A.Node. A.Node.r(x, y)"
    );
    assert_eq!(
        lowered(&file, &env, "r.b"),
        "forall x: B.Node. forall y: B.Node. B.Node.r(x, y)"
    );
}

#[test]
fn the_same_receiver_and_relation_name_declared_twice_is_an_error() {
    let err = type_error(
        r#"
metamodel A { entity Node { n: Int } }
metamodel M1 { relation A.Node.r(A.Node) }
metamodel M2 { relation A.Node.r(A.Node) }
"#,
    );
    assert_has(&err, &["duplicate relation 'A.Node.r'"]);
}

#[test]
fn the_most_specific_relation_declaration_wins() {
    let (file, env) = typecheck(
        r#"
metamodel M {
  entity Host { port: Int }
  subset Edge of Host
  subset Dmz of Edge
  relation Host.peers(Host)
  relation Edge.peers(Host)
}
rule r.host on M { summary "s" docs "d" invariant { for a: Host, b: Host assert a.peers(b) } }
rule r.edge on M { summary "s" docs "d" invariant { for a: Edge, b: Host assert a.peers(b) } }
rule r.dmz on M { summary "s" docs "d" invariant { for a: Dmz, b: Host assert a.peers(b) } }
"#,
    )
    .expect("a parent and a subset declaration are not ambiguous");
    assert!(lowered(&file, &env, "r.host").contains("M.Host.peers(a, b)"));
    assert!(lowered(&file, &env, "r.edge").contains("M.Edge.peers(a, b)"));
    assert!(lowered(&file, &env, "r.dmz").contains("M.Edge.peers(a, b)"));
}

#[test]
fn a_graph_relation_named_by_a_bare_name_must_be_unambiguous() {
    // `via: peers` names no receiver, so a parent and a subset declaration are ambiguous there;
    // spelling out the receiver selects one.
    let decls = r#"
metamodel M {
  entity Host { port: Int }
  subset Edge of Host
  relation Host.peers(Host)
  relation Edge.peers(Host)
}
"#;
    let ambiguous = format!(
        r#"{decls}
rule r.x on M {{ summary "s" docs "d" invariant {{ assert acyclic(peers) }} }}
"#
    );
    assert_has(
        &type_error(&ambiguous),
        &["ambiguous relation 'peers'", "M.Host.peers", "M.Edge.peers"],
    );
    let qualified = format!(
        r#"{decls}
rule r.x on M {{ summary "s" docs "d" invariant {{ assert acyclic(Host.peers) }} }}
"#
    );
    let (file, env) = typecheck(&qualified).unwrap();
    assert!(
        lowered(&file, &env, "r.x").contains("via: M.Host.peers")
            || lowered(&file, &env, "r.x").contains("M.Host.peers")
    );
}

// --- M-LANG-9: canonical literals -----------------------------------------------------------

#[test]
fn enum_literals_are_canonical_whichever_way_they_are_written() {
    let (file, env) = typecheck(
        r#"
metamodel A { enum S { X, Y } entity N { s: S } }
metamodel B { enum S { X, Z } entity N { s: S } }
rule r.short on A { summary "s" docs "d" invariant { for n: N assert n.s == S.X } }
rule r.long on A { summary "s" docs "d" invariant { for n: N assert n.s == A.S.X } }
rule r.other on B { summary "s" docs "d" invariant { for n: N assert n.s == S.X } }
"#,
    )
    .unwrap();
    let literal = |name: &str| -> CoreLit {
        let lowered = lower_rule(&env, rule(&file, name), &HashMap::new()).unwrap();
        let CoreFormula::Cmp {
            right: CoreTerm::Literal(lit),
            ..
        } = lowered.body
        else {
            panic!("expected a comparison with a literal");
        };
        lit
    };
    let a_x = CoreLit::Enum {
        enum_canonical: "A.S".into(),
        variant: "X".into(),
    };
    // Same value, different spelling and source position: equal and span-free.
    assert_eq!(literal("r.short"), a_x);
    assert_eq!(literal("r.long"), a_x);
    // The homonymous enum of the other metamodel is a different value.
    assert_eq!(
        literal("r.other"),
        CoreLit::Enum {
            enum_canonical: "B.S".into(),
            variant: "X".into(),
        }
    );
    // Serialization has no positions either.
    let json = serde_json::to_string(&a_x).unwrap();
    assert_eq!(json, r#"{"Enum":{"enum_canonical":"A.S","variant":"X"}}"#);
}

#[test]
fn bool_equality_between_formulas_is_resolved_not_rejected_at_lowering() {
    // `r.rel(x) == true`-style comparisons used to typecheck but fail to lower.
    let (file, env) = typecheck(
        r#"
metamodel M { entity N { f?: Int } relation N.next(N) }
rule r.x on M {
  summary "s" docs "d"
  invariant { for a: N, b: N assert a.next(b) == has(a.f) }
}
"#,
    )
    .unwrap();
    let text = lowered(&file, &env, "r.x");
    assert!(
        text.contains("M.N.next(a, b)") && text.contains("has(a.f)"),
        "{text}"
    );
}
