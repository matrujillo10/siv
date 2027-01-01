//! Regression tests for SMT encoding fidelity (shared attributes across bound metamodels, typed
//! relations, string domain, injective symbols, deterministic output, minimized cores, scope
//! validation and scope-qualified messages).

use siv_ir::ast::{Declaration, RuleDecl, SivFile};
use siv_ir::ir::{ResolvedBinder, ResolvedBinding};
use siv_lang::{parse_file, typecheck_files};
use siv_solver::smt::{SmtEncoder, attr_sym, bc_sym, has_sym, in_sym, rel_sym};
use siv_solver::{
    AnalysisReport, FindingKind, FindingSeverity, MergedModel, SolverConfig, SolverError,
    VerificationLevel, analyze_model, check_can_exist, merge_l0_package, merge_l1_project,
    synthesize_models,
};
use std::process::Command;

fn require_z3() -> bool {
    if std::env::var("SIV_SKIP_Z3").as_deref() == Ok("1") {
        eprintln!("SKIPPED: SIV_SKIP_Z3=1 set");
        return false;
    }
    let available = Command::new("z3")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !available {
        panic!(
            "z3 binary not found in PATH (install z3, or set SIV_SKIP_Z3=1 to explicitly skip solver tests locally)"
        );
    }
    true
}

fn cfg(scope: usize) -> SolverConfig {
    SolverConfig {
        scope,
        ..Default::default()
    }
}

fn rule(name: &str, mm: &str, body: &str) -> String {
    format!(
        "rule {name} on {mm} {{\n  summary \"s\"\n  docs \"d.md\"\n  invariant {{ {body} }}\n}}\n"
    )
}

fn l0_model(src: &str) -> MergedModel {
    let file = parse_file("t.siv", src).expect("parse");
    let env = typecheck_files(std::slice::from_ref(&file)).expect("typecheck");
    merge_l0_package(&env, &[file]).expect("merge")
}

/// Builds an L1 model: `bindings` are `(label, source_type, targets)`.
fn try_l1_model(src: &str, bindings: &[(&str, &str, &[&str])]) -> siv_solver::Result<MergedModel> {
    let file: SivFile = parse_file("t.siv", src).expect("parse");
    let env = typecheck_files(std::slice::from_ref(&file)).expect("typecheck");
    let rules: Vec<RuleDecl> = file
        .declarations
        .iter()
        .filter_map(|d| match d {
            Declaration::Rule(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let binder = ResolvedBinder {
        name: "app".into(),
        bindings: bindings
            .iter()
            .map(|(label, src_ty, targets)| ResolvedBinding {
                qualified_name: Some(format!("app.{label}")),
                source_type: (*src_ty).to_string(),
                filter: None,
                targets: targets.iter().map(|t| (*t).to_string()).collect(),
                exclusions: vec![],
                defined_in: siv_ir::Span::new("binder.siv", 1, 1, 0, 0),
            })
            .collect(),
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };
    merge_l1_project(&env, &rules, &[], None, &binder, None)
}

fn l1_model(src: &str, bindings: &[(&str, &str, &[&str])]) -> MergedModel {
    try_l1_model(src, bindings).expect("l1 merge")
}

fn kinds(report: &AnalysisReport) -> Vec<(FindingKind, String)> {
    report
        .findings
        .iter()
        .map(|f| (f.kind, f.subject.clone()))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// A-SOLV-2: attributes shared by the targets of one bound class are one SMT value
// ---------------------------------------------------------------------------------------------

fn shared_level_src(level_ty_b: &str) -> String {
    let low_body = if level_ty_b == "Int" {
        "for b: B assert b.level < 3"
    } else {
        "for b: B assert b.level != \"x\""
    };
    format!(
        "metamodel M1 {{ entity A {{ level: Int }} }}\nmetamodel M2 {{ entity B {{ level: {level_ty_b} }} }}\n{}{}",
        rule("m1.high", "M1", "for a: A assert a.level > 5"),
        rule("m2.low", "M2", low_body),
    )
}

#[test]
fn shared_attribute_across_bound_targets_is_one_value_in_smt() {
    if !require_z3() {
        return;
    }
    let src = shared_level_src("Int");
    // Without the shared binding each rule is satisfiable on its own: no failure.
    let model_a = l1_model(&src, &[("only_a", "src.Thing", &["M1.A"])]);
    let rep_a = analyze_model(&model_a, VerificationLevel::L1, &cfg(3)).unwrap();
    assert!(!rep_a.has_failures(false), "{rep_a:#?}");

    // A class bound to BOTH types is one object: `level > 5` and `level < 3` cannot both hold.
    let model = l1_model(&src, &[("both", "src.Thing", &["M1.A", "M2.B"])]);
    let rep = analyze_model(&model, VerificationLevel::L1, &cfg(3)).unwrap();
    let dead = rep
        .findings
        .iter()
        .find(|f| f.kind == FindingKind::DeadBoundClass && f.subject == "app.both")
        .unwrap_or_else(|| panic!("expected dead bound class app.both, got {rep:#?}"));
    assert_eq!(dead.severity, FindingSeverity::Fail);
    for needed in ["rule:m1.high", "rule:m2.low", "binder:app.both"] {
        assert!(
            dead.unsat_core.iter().any(|c| c == needed),
            "core should name {needed}: {:?}",
            dead.unsat_core
        );
    }
    assert!(
        dead.unsat_core
            .iter()
            .any(|c| c == "binder_shared_attrs:app.both"),
        "core should name the shared-attribute axiom: {:?}",
        dead.unsat_core
    );
}

#[test]
fn shared_optional_attribute_presence_is_equated_across_bound_targets() {
    if !require_z3() {
        return;
    }
    // M1.A.x is optional, M2.B.x is required: through one bound class `x` is always present, so a
    // rule demanding that A's `x` is absent can never be satisfied by a member of the class.
    let src = format!(
        "metamodel M1 {{ entity A {{ x?: Int }} }}\nmetamodel M2 {{ entity B {{ x: Int }} }}\n{}{}",
        rule("m1.absent", "M1", "for a: A assert not has(a.x)"),
        rule("m2.any", "M2", "for b: B assert b.x > 0"),
    );
    let model = l1_model(&src, &[("both", "src.Thing", &["M1.A", "M2.B"])]);
    let rep = analyze_model(&model, VerificationLevel::L1, &cfg(3)).unwrap();
    assert!(
        kinds(&rep).contains(&(FindingKind::DeadBoundClass, "app.both".to_string())),
        "{rep:#?}"
    );

    // Both optional: presence is equated, so `has` on one side and `not has` on the other conflict.
    let src2 = format!(
        "metamodel M1 {{ entity A {{ x?: Int }} }}\nmetamodel M2 {{ entity B {{ x?: Int }} }}\n{}{}",
        rule("m1.has", "M1", "for a: A assert has(a.x)"),
        rule("m2.not_has", "M2", "for b: B assert not has(b.x)"),
    );
    let model2 = l1_model(&src2, &[("both", "src.Thing", &["M1.A", "M2.B"])]);
    let rep2 = analyze_model(&model2, VerificationLevel::L1, &cfg(3)).unwrap();
    assert!(
        kinds(&rep2).contains(&(FindingKind::DeadBoundClass, "app.both".to_string())),
        "{rep2:#?}"
    );
}

#[test]
fn previous_shared_attributes_preserve_values_and_presence_without_pinning_current_values() {
    if !require_z3() {
        return;
    }
    let check = |first: &str, second: &str| {
        let src = format!(
            "metamodel M1 {{ entity A {{ n: Int x?: Int y?: Int }} }}\n\
             metamodel M2 {{ entity B {{ n: Int x?: Int y: Int }} }}\n\
             temporal {}temporal {}",
            rule(
                "m1.first",
                "M1",
                &format!("for a: A when exists(previous.a) assert {first}")
            ),
            rule(
                "m2.second",
                "M2",
                &format!("for b: B when exists(previous.b) assert {second}")
            ),
        );
        let model = l1_model(&src, &[("both", "src.Thing", &["M1.A", "M2.B"])]);
        analyze_model(&model, VerificationLevel::L1, &cfg(3)).unwrap()
    };

    let valid = check("previous.a.n == 1", "b.n == 2");
    assert!(!valid.has_failures(false), "{valid:#?}");
    for (first, second) in [
        ("previous.a.n == 1", "previous.b.n == 2"),
        ("has(previous.a.x)", "not has(previous.b.x)"),
        ("not has(previous.a.y)", "previous.b.y > 0"),
    ] {
        let rep = check(first, second);
        assert!(
            rep.findings
                .iter()
                .any(|f| f.kind == FindingKind::DeadAntecedent
                    && f.subject.ends_with("@ app.both")
                    && f.unsat_core
                        .iter()
                        .any(|label| label == "binder_shared_attrs:app.both")),
            "{first}, {second}: {rep:#?}"
        );
    }
}

#[test]
fn total_previous_prohibition_covers_only_subsets_on_that_snapshot() {
    if !require_z3() {
        return;
    }
    let check = |domain: &str, body: &str| {
        let src = format!(
            "metamodel M {{ entity A {{ n: Int }} subset S of A }}\n\
             temporal prohibition {}temporal {}",
            rule("m.ban", "M", &format!("for a: {domain}")),
            rule("m.sub", "M", body),
        );
        analyze_model(&l0_model(&src), VerificationLevel::L0, &cfg(2)).unwrap()
    };
    let rep = check("previous.A", "for s: previous.S assert previous.s.n > 0");
    assert!(!rep.has_failures(false), "{rep:#?}");
    for (domain, body) in [
        ("A", "for s: previous.S assert false"),
        ("previous.A", "for s: S assert false"),
    ] {
        let rep = check(domain, body);
        assert!(rep.has_failures(false), "{domain}: {rep:#?}");
    }
}

#[test]
fn shared_field_with_incompatible_types_is_a_hard_error_naming_class_types_and_field() {
    let src = shared_level_src("String");
    let err = try_l1_model(&src, &[("both", "src.Thing", &["M1.A", "M2.B"])])
        .expect_err("incompatible shared field types must fail closed");
    let msg = err.to_string();
    for needle in ["app.both", "M1.A", "M2.B", "level", "int", "string"] {
        assert!(
            msg.to_lowercase().contains(&needle.to_lowercase()),
            "message should mention {needle}: {msg}"
        );
    }

    // The encoder re-validates, so a hand-built model cannot bypass the merger check.
    let ok_model = l1_model(
        &shared_level_src("Int"),
        &[("both", "src.Thing", &["M1.A", "M2.B"])],
    );
    let mut bad_model = ok_model.clone();
    let bad_env_src = shared_level_src("String");
    let bad_file = parse_file("t.siv", &bad_env_src).unwrap();
    bad_model.env = typecheck_files(std::slice::from_ref(&bad_file)).unwrap();
    let mut enc = SmtEncoder::new(&bad_model, 2);
    let err = enc
        .emit_prelude()
        .expect_err("encoder must reject incompatible shared field types");
    assert!(err.to_string().contains("incompatible types"), "{err}");
}

// ---------------------------------------------------------------------------------------------
// A-SOLV-3: relations only link members of their receiver/parameter types
// ---------------------------------------------------------------------------------------------

#[test]
fn reaches_cannot_route_through_phantom_slots() {
    if !require_z3() {
        return;
    }
    let src = format!(
        "metamodel G {{ entity Node {{ n: Int }} relation Node.e(Node) }}\n{}{}",
        rule("g.no_edges", "G", "for a: Node, b: Node forbid a.e(b)"),
        rule(
            "g.path",
            "G",
            "for a: Node, b: Node when a.n == 1 and b.n == 2 assert a.reaches(b, via: e)"
        ),
    );
    let model = l0_model(&src);
    let rep = analyze_model(&model, VerificationLevel::L0, &cfg(4)).unwrap();
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::DeadAntecedent
                && f.subject == "g.path"
                && f.severity == FindingSeverity::Fail),
        "the guard of g.path is dead (no edges between Nodes exist), got {rep:#?}"
    );
}

#[test]
fn relation_variables_are_guarded_by_endpoint_membership_axioms() {
    let src = format!(
        "metamodel G {{ entity Node {{ n: Int }} subset Hub of Node relation Node.e(Hub) }}\n{}",
        rule("g.any", "G", "for a: Node assert a.n > 0"),
    );
    let model = l0_model(&src);
    let mut enc = SmtEncoder::new(&model, 2);
    let prelude = enc.emit_prelude().unwrap();
    let axiom = format!(
        "(=> {} (and {} {}))",
        rel_sym("G.Node.e", &[0, 1]),
        in_sym("G.Node", 0),
        in_sym("G.Hub", 1)
    );
    assert!(
        prelude.contains(&axiom),
        "prelude should contain `{axiom}`:\n{prelude}"
    );
}

// ---------------------------------------------------------------------------------------------
// M-SOLV-1: string domain
// ---------------------------------------------------------------------------------------------

#[test]
fn distinct_entities_can_hold_distinct_non_literal_strings() {
    if !require_z3() {
        return;
    }
    // Names must differ whenever `n` differs, and "a" is forbidden. With a single shared sentinel
    // for every non-literal string the guard of the uniqueness rule used to look dead.
    let src = format!(
        "metamodel M {{ entity X {{ n: Int name: String }} }}\n{}{}",
        rule(
            "m.unique_names",
            "M",
            "for a: X, b: X when a.n != b.n assert a.name != b.name"
        ),
        rule("m.not_a", "M", "for x: X assert x.name != \"a\""),
    );
    let model = l0_model(&src);
    let rep = analyze_model(&model, VerificationLevel::L0, &cfg(4)).unwrap();
    assert!(
        !rep.has_failures(true),
        "uniqueness rule is satisfiable with distinct non-literal strings: {rep:#?}"
    );
}

#[test]
fn string_domain_covers_literals_plus_one_fresh_string_per_slot() {
    let src = format!(
        "metamodel M {{ entity X {{ name: String }} }}\n{}",
        rule(
            "m.lits",
            "M",
            "for x: X assert x.name == \"a\" or x.name == \"b\""
        ),
    );
    let model = l0_model(&src);
    let mut enc = SmtEncoder::new(&model, 3);
    let prelude = enc.emit_prelude().unwrap();
    // 2 literals + scope 3 => codes 0..5 (exclusive upper bound 5)
    assert!(
        prelude.contains(&format!(
            "(assert (and (>= {0} 0) (< {0} 5)))",
            attr_sym("M.X", "name", 0)
        )),
        "{prelude}"
    );
}

#[test]
fn synthesized_worlds_decode_distinct_non_literal_codes_to_distinct_strings() {
    if !require_z3() {
        return;
    }
    let src = format!(
        "metamodel M {{ entity X {{ n: Int name: String }} }}\n{}",
        rule(
            "m.unique_names",
            "M",
            "for a: X, b: X when a.n != b.n assert a.name != b.name"
        ),
    );
    let model = l0_model(&src);
    let models = synthesize_models(&model, 4, false, &cfg(3)).unwrap();
    assert!(!models.is_empty());
    let enc = SmtEncoder::new(&model, 3);
    for m in &models {
        let mut by_code = std::collections::BTreeMap::new();
        for i in 0..3 {
            if let Some(code) = m.assignments.get(&attr_sym("M.X", "name", i)) {
                by_code.insert(
                    code.parse::<i64>().unwrap(),
                    enc.strings.decode(code.parse().unwrap()),
                );
            }
        }
        let decoded: std::collections::BTreeSet<&String> = by_code.values().collect();
        assert_eq!(
            decoded.len(),
            by_code.len(),
            "distinct codes must decode to distinct strings: {by_code:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// B-SOLV-1: injective symbols
// ---------------------------------------------------------------------------------------------

#[test]
fn symbols_for_names_that_used_to_collide_are_distinct() {
    assert_ne!(
        attr_sym("M.A", "b_c", 0),
        attr_sym("M.A_b", "c", 0),
        "root/field boundary must not collide"
    );
    assert_ne!(has_sym("M.A", "b_c", 0), has_sym("M.A_b", "c", 0));
    assert_ne!(in_sym("A.b_c", 0), in_sym("A_b.c", 0));
    assert_ne!(bc_sym("app.x_y", 1), bc_sym("app_x.y", 1));
    assert_ne!(rel_sym("M.A.r_1", &[0, 1]), rel_sym("M.A.r", &[1, 0, 1]));
    assert_ne!(rel_sym("M.A.r", &[1, 0]), rel_sym("M.A.r_1", &[0]));
}

#[test]
fn types_with_colliding_legacy_symbols_do_not_alias_in_a_bound_class() {
    if !require_z3() {
        return;
    }
    // `M.A.b_c` and `M.A_b.c` used to sanitize to the same SMT symbol: the second declaration was
    // rejected by the solver (or, had it been accepted, would have silently identified the two
    // attributes of a bound class and reported a false conflict).
    let src = format!(
        "metamodel M {{ entity A {{ b_c: Int }} entity A_b {{ c: Int }} }}\n{}{}",
        rule("m.high", "M", "for a: A assert a.b_c > 5"),
        rule("m.low", "M", "for b: A_b assert b.c < 3"),
    );
    let model = l1_model(&src, &[("both", "src.Thing", &["M.A", "M.A_b"])]);
    let rep = analyze_model(&model, VerificationLevel::L1, &cfg(3)).unwrap();
    assert!(
        !rep.has_failures(true),
        "unrelated fields must stay independent: {rep:#?}"
    );
}

// ---------------------------------------------------------------------------------------------
// B-SOLV-2: deterministic SMT text
// ---------------------------------------------------------------------------------------------

fn full_smt(src: &str, scope: usize) -> String {
    let model = l0_model(src);
    let mut enc = SmtEncoder::new(&model, scope);
    let mut out = enc.emit_prelude().unwrap();
    for r in &model.rules {
        out.push_str(&enc.encode_rule(r).unwrap());
        out.push('\n');
    }
    out.push_str(&enc.take_pending_decls());
    out
}

fn many_subsets_src(reverse: bool) -> String {
    let mut subsets: Vec<String> = (0..9).map(|i| format!("  subset S{i} of Base\n")).collect();
    let mut fields = ["a: Int", "b: String", "c: Bool", "d?: Int"];
    let mut rels: Vec<String> = ["calls", "owns", "reads"]
        .iter()
        .map(|r| format!("  relation Base.{r}(Base)\n"))
        .collect();
    if reverse {
        subsets.reverse();
        fields.reverse();
        rels.reverse();
    }
    format!(
        "metamodel M {{\n  entity Base {{ {} }}\n{}{}}}\n{}{}",
        fields.join(" "),
        subsets.concat(),
        rels.concat(),
        rule("m.pos", "M", "for x: S3 assert x.a > 0"),
        rule("m.cycle", "M", "assert acyclic(calls)"),
    )
}

#[test]
fn smt_text_is_byte_identical_across_runs_and_declaration_order() {
    let a1 = full_smt(&many_subsets_src(false), 3);
    // Re-typechecking builds fresh hash maps (fresh random hasher keys): text must not change.
    for _ in 0..4 {
        assert_eq!(a1, full_smt(&many_subsets_src(false), 3));
    }
    // Declaration order of subsets, fields and relations is not semantic.
    let b = full_smt(&many_subsets_src(true), 3);
    assert_eq!(a1, b, "SMT text must not depend on declaration order");
}

// ---------------------------------------------------------------------------------------------
// B-SOLV-4: core minimization
// ---------------------------------------------------------------------------------------------

#[test]
fn prelude_enables_core_minimization() {
    let model = l0_model(&format!(
        "metamodel M {{ entity X {{ v: Int }} }}\n{}",
        rule("m.r", "M", "for x: X assert x.v > 0")
    ));
    let mut enc = SmtEncoder::new(&model, 2);
    let prelude = enc.emit_prelude().unwrap();
    assert!(prelude.contains("(set-option :smt.core.minimize true)"));
    // The option must precede the first assertion/declaration for Z3 to honor it.
    assert!(prelude.find(":smt.core.minimize").unwrap() < prelude.find("declare-const").unwrap());
}

#[test]
fn global_unsat_core_is_minimal_and_exception_toggles_are_not_in_it() {
    if !require_z3() {
        return;
    }
    // r_a (some X has v > 5) and r_b (every X has v < 3) conflict; r_c/r_d are satisfiable noise.
    let src = format!(
        "metamodel M {{ entity X {{ v: Int w: Int }} }}\n{}{}{}{}",
        rule("m.r_a", "M", "assert exists x: X where x.v > 5"),
        rule("m.r_b", "M", "for x: X assert x.v < 3"),
        rule("m.r_c", "M", "for x: X assert x.w >= 0"),
        rule("m.r_d", "M", "for x: X assert x.w < 100"),
    );
    let model = l0_model(&src);
    let rep = analyze_model(&model, VerificationLevel::L0, &cfg(3)).unwrap();
    let global = rep
        .findings
        .iter()
        .find(|f| f.kind == FindingKind::GlobalUnsat)
        .unwrap_or_else(|| panic!("expected global unsat: {rep:#?}"));
    let mut core = global.unsat_core.clone();
    core.sort();
    assert_eq!(
        core,
        vec!["rule:m.r_a".to_string(), "rule:m.r_b".to_string()],
        "core must be exactly the two conflicting rules"
    );
    assert!(
        global.message.contains("within scope 3"),
        "message must be scope-qualified: {}",
        global.message
    );
}

#[test]
fn unsat_core_names_binder_axioms_and_has_no_exception_labels() {
    if !require_z3() {
        return;
    }
    let src = shared_level_src("Int");
    let model = l1_model(&src, &[("both", "src.Thing", &["M1.A", "M2.B"])]);
    let rep = analyze_model(&model, VerificationLevel::L1, &cfg(2)).unwrap();
    for f in &rep.findings {
        assert!(
            f.unsat_core.iter().all(|c| !c.starts_with("exception:")),
            "{f:?}"
        );
    }
    let dead = rep
        .findings
        .iter()
        .find(|f| f.kind == FindingKind::DeadBoundClass)
        .expect("dead bound class");
    assert!(dead.unsat_core.iter().any(|c| c == "binder:app.both"));
}

// ---------------------------------------------------------------------------------------------
// B-SOLV-3: scope validation
// ---------------------------------------------------------------------------------------------

#[test]
fn scope_zero_is_rejected_with_a_clear_error_everywhere() {
    let model = l0_model(&format!(
        "metamodel M {{ entity X {{ v: Int }} }}\n{}",
        rule("m.r", "M", "for x: X assert x.v > 0")
    ));
    let bad = cfg(0);
    for err in [
        analyze_model(&model, VerificationLevel::L0, &bad).unwrap_err(),
        synthesize_models(&model, 1, false, &bad).unwrap_err(),
    ] {
        assert!(matches!(
            err,
            SolverError::InvalidScope { scope: 0, min: 1 }
        ));
        assert!(err.to_string().contains("scope 0"), "{err}");
        assert!(err.to_string().contains("at least 1"), "{err}");
    }
    let sc_file = parse_file("s.siv", "scenario s on M expect pass { X x1 { v: 1 } }").unwrap();
    let Declaration::Scenario(sc) = &sc_file.declarations[0] else {
        panic!("scenario");
    };
    let err = check_can_exist(&model, sc, &bad).unwrap_err();
    assert!(matches!(err, SolverError::InvalidScope { .. }));
}

#[test]
fn scope_one_is_valid_and_produces_well_formed_smt() {
    if !require_z3() {
        return;
    }
    let src = format!(
        "metamodel G {{ entity Node {{ n: Int }} relation Node.e(Node) }}\n{}{}",
        rule("g.acyclic", "G", "assert acyclic(e)"),
        rule("g.count", "G", "assert count(x: Node) <= 1"),
    );
    let model = l0_model(&src);
    let rep = analyze_model(&model, VerificationLevel::L0, &cfg(1)).unwrap();
    assert!(!rep.has_errors(), "{rep:#?}");
}

// ---------------------------------------------------------------------------------------------
// M-SOLV-2 (cheap part): findings state the scope they were established within
// ---------------------------------------------------------------------------------------------

#[test]
fn failure_messages_mention_the_scope() {
    if !require_z3() {
        return;
    }
    let src = format!(
        "metamodel M {{ entity Item {{ n: Int }} }}\n{}",
        rule(
            "m.bad_guard",
            "M",
            "for i: Item when i.n > 5 and i.n < 3 assert i.n == 0"
        )
    );
    let model = l0_model(&src);
    let rep = analyze_model(&model, VerificationLevel::L0, &cfg(5)).unwrap();
    assert!(!rep.findings.is_empty());
    for f in rep
        .findings
        .iter()
        .filter(|f| f.kind != FindingKind::Inconclusive)
    {
        assert!(
            f.message.contains("scope 5"),
            "finding should state its scope: {}",
            f.message
        );
    }
}

// ---------------------------------------------------------------------------------------------
// M3: `let`-bound min/max folds (linear SMT text)
// ---------------------------------------------------------------------------------------------

fn rule_smt_len(src: &str, scope: usize) -> usize {
    let model = l0_model(src);
    let mut enc = SmtEncoder::new(&model, scope);
    enc.emit_prelude().unwrap();
    model
        .rules
        .iter()
        .map(|r| enc.encode_rule(r).unwrap().len())
        .sum()
}

#[test]
fn min_max_encoding_is_linear_in_scope() {
    // Before the `let` threading, the accumulator was substituted textually (twice per slot), so
    // the text doubled with every slot: 2^scope.
    let src = format!(
        "metamodel M {{ entity U {{ n: Int }} }}\n{}",
        rule(
            "m.mm",
            "M",
            "assert min(u.n for u: U) < max(u.n for u: U where u.n > 0)"
        )
    );
    // Checked one doubling at a time so a regression fails fast instead of exhausting memory.
    let mut prev = (2, rule_smt_len(&src, 2));
    for k in [4, 8, 16, 32] {
        let size = rule_smt_len(&src, k);
        assert!(
            size < 3 * prev.1,
            "doubling the scope ({} -> {k}) must roughly double the text, got {} -> {size} bytes",
            prev.0,
            prev.1
        );
        prev = (k, size);
    }
    assert!(
        prev.1 < 40_000,
        "scope 32 min/max fold must stay small, got {} bytes",
        prev.1
    );
}

#[test]
fn nested_min_max_is_at_most_polynomial_in_scope() {
    // An aggregate inside the value of another is instantiated once per outer slot (quadratic),
    // but never exponential.
    let src = format!(
        "metamodel M {{ entity U {{ n: Int }} }}\n{}",
        rule(
            "m.nested",
            "M",
            "assert max(u.n - min(w.n for w: U) for u: U) < 100"
        )
    );
    // Checked step by step so a regression fails fast instead of exhausting memory.
    let mut prev = (4usize, rule_smt_len(&src, 4));
    for k in [6usize, 8, 12, 16] {
        let size = rule_smt_len(&src, k);
        let quadratic = (k * k) as f64 / (prev.0 * prev.0) as f64;
        assert!(
            (size as f64) < prev.1 as f64 * quadratic * 1.3,
            "nested folds must grow at most quadratically: scope {} -> {k}: {} -> {size} bytes",
            prev.0,
            prev.1
        );
        prev = (k, size);
    }
}

#[test]
fn let_bound_names_never_collide_between_folds() {
    let src = format!(
        "metamodel M {{ entity U {{ n: Int }} }}\n{}",
        rule(
            "m.two",
            "M",
            "assert min(u.n for u: U) == 1 and min(u.n for u: U) == 1 and max(u.n - min(w.n for w: U) for u: U) < 100"
        )
    );
    let model = l0_model(&src);
    let mut enc = SmtEncoder::new(&model, 3);
    enc.emit_prelude().unwrap();
    let text = enc.encode_rule(&model.rules[0]).unwrap();
    // Every fold has its own numbered `let` names: `(let ((mm<N>_c0 ...` occurs once per fold.
    let mut opens: Vec<&str> = text
        .split("(let ((mm")
        .skip(1)
        .filter_map(|s| s.split('_').next())
        .collect();
    let total = opens.len();
    opens.sort_unstable();
    opens.dedup();
    assert!(
        opens.len() >= 3,
        "expected >= 3 distinct folds, got {opens:?}"
    );
    assert!(
        total >= opens.len() * 3,
        "each fold binds one name per slot"
    );
    // The text is balanced.
    let depth = text.chars().fold(0i64, |d, c| match c {
        '(' => d + 1,
        ')' => d - 1,
        _ => d,
    });
    assert_eq!(depth, 0);
}

#[test]
fn min_max_results_are_unchanged_by_let_binding() {
    if !require_z3() {
        return;
    }
    // Models must satisfy the aggregates exactly: min/max of the live values, ignoring dead slots.
    let src = format!(
        "metamodel M {{ entity U {{ n: Int }} }}\n{}{}",
        rule(
            "m.exact",
            "M",
            "assert count(u: U) == 3 and min(u.n for u: U) == 5 and max(u.n for u: U) == 9"
        ),
        rule(
            "m.nested_exact",
            "M",
            "assert max(u.n - min(w.n for w: U) for u: U) == 4"
        )
    );
    let model = l0_model(&src);
    let models = synthesize_models(&model, 3, false, &cfg(5)).unwrap();
    assert!(!models.is_empty());
    for m in &models {
        let live: Vec<i64> = (0..5)
            .filter(|&i| m.assignments.get(&in_sym("M.U", i)).map(String::as_str) == Some("true"))
            .map(|i| {
                m.assignments
                    .get(&attr_sym("M.U", "n", i))
                    .and_then(|v| v.parse().ok())
                    .expect("live attribute value requested via get-value")
            })
            .collect();
        assert_eq!(live.len(), 3, "{live:?}");
        assert_eq!(*live.iter().min().unwrap(), 5, "{live:?}");
        assert_eq!(*live.iter().max().unwrap(), 9, "{live:?}");
    }

    // And contradictions through min/max are still found (min > max over a non-empty set).
    let bad = format!(
        "metamodel M {{ entity U {{ n: Int }} }}\n{}{}",
        rule("m.some", "M", "assert count(u: U) >= 1"),
        rule(
            "m.contra",
            "M",
            "assert min(u.n for u: U) > max(u.n for u: U)"
        )
    );
    let report = analyze_model(&l0_model(&bad), VerificationLevel::L0, &cfg(4)).unwrap();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::GlobalUnsat),
        "{report:#?}"
    );
}

#[test]
fn exists_type_and_parameter_scale_preserve_smt_and_consistency() {
    let metamodel = "metamodel M { entity Task { cost: Int } subset Test of Task }";
    let compact = format!(
        "{metamodel}\n{}",
        rule(
            "m.check(rate: Int = 2)",
            "M",
            "assert exists(Test) and rate * count(t: Test) <= 3"
        )
    );
    let expanded = format!(
        "{metamodel}\n{}",
        rule(
            "m.check",
            "M",
            "assert (exists x: M.Test where true) and 2 * count(t: Test) <= 3"
        )
    );
    assert_eq!(full_smt(&compact, 3), full_smt(&expanded, 3));
    if !require_z3() {
        return;
    }
    for (size, unsat) in [(0, true), (1, false), (2, true)] {
        let src = format!(
            "{compact}\n{}",
            rule("m.size", "M", &format!("assert count(t: Test) == {size}"))
        );
        let report = analyze_model(&l0_model(&src), VerificationLevel::L0, &cfg(3)).unwrap();
        assert_eq!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::GlobalUnsat),
            unsat,
            "size {size}: {report:#?}"
        );
    }
}

#[test]
fn a_temporal_prohibition_cannot_depend_on_a_modified_unpaired_entity() {
    if !require_z3() {
        return;
    }
    for (domain, change) in [("A", "added(a)"), ("previous.A", "deleted(a)")] {
        for guard in [change.to_owned(), format!("{change} and modified(a)")] {
            let src = format!(
                "metamodel M {{ entity A {{ n: Int }} }}\ntemporal prohibition {}",
                rule("m.ban", "M", &format!("for a: {domain} when {guard}")),
            );
            let report = analyze_model(&l0_model(&src), VerificationLevel::L0, &cfg(2)).unwrap();
            if guard == change {
                assert!(!report.has_failures(false), "{report:#?}");
            } else {
                assert!(
                    report
                        .findings
                        .iter()
                        .any(|f| f.kind == FindingKind::DeadAntecedent
                            && f.severity == FindingSeverity::Fail
                            && f.subject == "m.ban"),
                    "{report:#?}"
                );
            }
        }
    }
}

#[test]
fn literal_text_constraints_are_exact_even_when_disjunctive() {
    if !require_z3() {
        return;
    }
    let check = |test: &str| {
        let src = format!(
            "metamodel M {{ entity X {{ name: String alias: String }} }}\n{}",
            rule(
                "m.test",
                "M",
                &format!(
                    "for x: X when starts_with(x.name, \"ab\") or ends_with(x.name, \"ab\") assert {test}"
                )
            ),
        );
        let model = l0_model(&src);
        !synthesize_models(&model, 1, false, &cfg(1))
            .unwrap()
            .is_empty()
    };
    assert!(check(
        r#"contains(x.name, "a") and starts_with(x.name, "x")"#
    ));
    assert!(check(
        r#"ends_with(x.name, "b") and starts_with(x.name, "abx")"#
    ));
    for impossible in [
        r#"not contains(x.name, "b")"#,
        r#"not starts_with(x.name, "a") and not ends_with(x.name, "b")"#,
        r#"starts_with(x.name, "z") and starts_with(x.name, "y")"#,
        r#"ends_with(x.name, "a") and ends_with(x.name, "b")"#,
        r#"contains(x.name, "xyz") and not contains(x.name, "y")"#,
        r#"x.name == x.alias and not contains(x.alias, "ab")"#,
        r#"not starts_with(x.name, "") or not ends_with(x.name, "") or not contains(x.name, "")"#,
        r#"not contains("abc", "bc")"#,
    ] {
        assert!(!check(impossible), "{impossible}");
    }
}

#[test]
fn text_predicates_pin_new_scenario_literals_on_both_snapshots() {
    if !require_z3() {
        return;
    }
    let src = format!(
        "metamodel M {{ entity X {{ name: String }} }}\ntemporal {}",
        rule(
            "m.keep",
            "M",
            r#"for x: X when exists(previous.x) and starts_with(previous.x.name, "🚀") assert ends_with(x.name, "é") and contains(x.name, "𝄞")"#
        ),
    );
    let model = l0_model(&src);
    for (old, now, allowed) in [
        ("🚀old", "new𝄞é", true),
        ("🚀old", "new𝄞e\u{301}", false),
        ("🚀old", "newé", false),
        ("other", "new", true),
        ("🚀𝄞é", "🚀𝄞é", true),
        ("🚀!", "🚀!", false),
    ] {
        let scenario = format!(
            r#"scenario s on M expect pass {{
            previous {{ X before {{ name: "{old}" }} }}
            current {{ X after {{ name: "{now}" }} }}
            pair after with before modified true
        }}"#
        );
        let f = parse_file("case.siv", &scenario).unwrap();
        let Declaration::Scenario(sc) = &f.declarations[0] else {
            unreachable!()
        };
        let result = check_can_exist(&model, sc, &cfg(1)).unwrap();
        assert!(!result.inconclusive);
        assert_eq!(result.can_exist, allowed, "{old:?} → {now:?}");
    }
}

#[test]
fn fresh_text_ids_decode_distinct_unicode_witnesses_and_check_their_bits() {
    if !require_z3() {
        return;
    }
    // Keep two fields equal and require every slot to hold a distinct string
    // with the very same signature. No input literal satisfies all three tests.
    let src = format!(
        "metamodel M {{ entity X {{ name: String alias: String }} }}\n{}{}{}",
        rule(
            "m.names",
            "M",
            "for x: X assert x.name == x.alias and starts_with(x.name, \"a🚀\") and ends_with(x.name, \"🚀a\") and contains(x.name, \"\0\u{10ffff}\") and not contains(x.name, \"🚀🚀\")"
        ),
        rule(
            "m.unique",
            "M",
            "for x: X, y: X when x != y assert x.name != y.name"
        ),
        rule("m.size", "M", "assert count(x: X) == 6"),
    );
    let model = l0_model(&src);
    let mut enc = SmtEncoder::new(&model, 6);
    let prelude = enc.emit_prelude().unwrap();
    assert!(prelude.contains("(set-logic QF_LIA)"));
    assert!(!prelude.contains("str."));
    // Only 'name' is tested. 'alias' can still reuse its ID. Reserving
    // signatures for every field would double this prelude's symbol count.
    assert_eq!(prelude.matches("(declare-const text_").count(), 4 * 6);
    let unrestricted = enc.strings.n_literals() as i64 + 6;
    assert!(
        enc.decode_string("M.X", "name", unrestricted, &Default::default())
            .is_err()
    );
    assert!(
        enc.decode_string("M.X", "alias", unrestricted, &Default::default())
            .is_ok()
    );
    let worlds = synthesize_models(&model, 1, false, &cfg(6)).unwrap();
    let values = &worlds[0].assignments;
    let mut names = std::collections::BTreeSet::new();
    for slot in 0..6 {
        let id = values[&attr_sym("M.X", "name", slot)]
            .parse::<i64>()
            .unwrap();
        assert_eq!(values[&attr_sym("M.X", "alias", slot)], id.to_string());
        let name = enc.decode_string("M.X", "name", id, values).unwrap();
        assert!(
            name.starts_with("a🚀")
                && name.ends_with("🚀a")
                && name.contains("\0\u{10ffff}")
                && !name.contains("🚀🚀")
        );
        assert!(names.insert(name));
        assert!(
            enc.decode_string("M.X", "name", id, &Default::default())
                .is_err()
        );
    }
}

#[test]
fn untested_fields_can_alias_distinct_fresh_text_ids_beyond_the_slot_count() {
    if !require_z3() {
        return;
    }
    // One slot requires three fresh IDs. Two carry text predicates and
    // their aliases must decode identically. The third can use the remaining pool.
    let src = format!(
        "metamodel M {{ entity X {{ a: String b: String c: String d: String e: String }} }}\n{}",
        rule(
            "m.aliases",
            "M",
            r#"for f: X assert f.a == f.b and f.c == f.d
                and starts_with(f.a, "x") and starts_with(f.c, "y")
                and f.a != "x" and f.c != "y"
                and f.e != f.b and f.e != f.d and f.e != "x" and f.e != "y""#
        )
    );
    let model = l0_model(&src);
    let enc = SmtEncoder::new(&model, 1);
    let worlds = synthesize_models(&model, 1, false, &cfg(1)).unwrap();
    let values = &worlds[0].assignments;
    let decode = |field| {
        let id = values[&attr_sym("M.X", field, 0)].parse().unwrap();
        enc.decode_string("M.X", field, id, values).unwrap()
    };
    let [a, b, c, d, e] = ["a", "b", "c", "d", "e"].map(decode);
    assert_eq!(a, b);
    assert_eq!(c, d);
    assert!(a.starts_with('x') && a != "x");
    assert!(c.starts_with('y') && c != "y");
    assert!(e != b && e != d && e != "x" && e != "y");
}

#[test]
fn two_observable_signatures_on_one_fresh_id_produce_two_worlds() {
    if !require_z3() {
        return;
    }
    let src = format!(
        "metamodel M {{ entity X {{ name: String }} }}\n{}",
        rule(
            "m.changes",
            "M",
            r#"for x: X assert x.name != "z" and (contains(x.name, "z") or not contains(x.name, "z"))"#
        )
    );
    let model = l0_model(&src);
    let enc = SmtEncoder::new(&model, 1);
    let worlds = synthesize_models(&model, 4, false, &cfg(1)).unwrap();
    assert_eq!(worlds.len(), 2, "{worlds:?}");
    let values: Vec<_> = worlds
        .iter()
        .map(|w| enc.decode_string("M.X", "name", 1, &w.assignments).unwrap())
        .collect();
    assert_ne!(values[0].contains('z'), values[1].contains('z'));
    // Neither witness becomes a positive prefix/suffix by a missing gap.
    let src = format!(
        "metamodel M {{ entity X {{ name: String }} }}\n{}",
        rule(
            "m.inner",
            "M",
            r#"for x: X assert contains(x.name, "ab") and not starts_with(x.name, "a") and not ends_with(x.name, "b")"#
        )
    );
    let model = l0_model(&src);
    let enc = SmtEncoder::new(&model, 1);
    let world = synthesize_models(&model, 1, false, &cfg(1)).unwrap();
    let id = world[0].assignments[&attr_sym("M.X", "name", 0)]
        .parse()
        .unwrap();
    let value = enc
        .decode_string("M.X", "name", id, &world[0].assignments)
        .unwrap();
    assert!(value.contains("ab") && !value.starts_with('a') && !value.ends_with('b'));
}

#[test]
fn text_signatures_follow_one_root_while_bound_targets_still_share_values() {
    if !require_z3() {
        return;
    }
    for (other, blocked) in [("xyz", false), ("abc", true)] {
        let src = format!(
            "metamodel M {{ entity A {{ name: String }} subset Active of A entity B {{ name: String }} entity Spare {{ name: String }} }}\n{}{}",
            rule(
                "m.a",
                "M",
                r#"for a: Active assert starts_with(a.name, "xy") and a.name != "xy""#
            ),
            rule(
                "m.b",
                "M",
                &format!("for b: B assert b.name == \"{other}\"")
            ),
        );
        let model = l1_model(&src, &[("both", "raw.Item", &["M.Active", "M.B"])]);
        let mut enc = SmtEncoder::new(&model, 2);
        // B shares the value through the binding. Spare only shares the field name.
        // Neither type needs additional signatures.
        assert_eq!(
            enc.emit_prelude()
                .unwrap()
                .matches("(declare-const text_")
                .count(),
            2
        );
        let unrestricted = enc.strings.n_literals() as i64 + 2;
        assert!(
            enc.decode_string("M.A", "name", unrestricted, &Default::default())
                .is_err()
        );
        assert!(
            enc.decode_string("M.B", "name", unrestricted, &Default::default())
                .is_ok()
        );
        let rep = analyze_model(&model, VerificationLevel::L1, &cfg(2)).unwrap();
        assert_eq!(rep.has_failures(false), blocked, "{rep:#?}");
        if blocked {
            assert!(
                rep.findings
                    .iter()
                    .any(|f| f.kind == FindingKind::DeadBoundClass
                        && f.subject == "app.both"
                        && f.unsat_core
                            .iter()
                            .any(|c| c == "binder_shared_attrs:app.both")),
                "{rep:#?}"
            );
        }
    }
}

#[test]
fn temporal_subset_aliases_decode_shared_text_ids_across_snapshots() {
    if !require_z3() {
        return;
    }
    let src = format!(
        "metamodel M {{ entity X {{ name: String alias: String }} subset Public of X entity Spare {{ name: String }} }}\ntemporal {}{}{}",
        rule(
            "m.old",
            "M",
            r#"for x: previous.Public when exists(x) assert starts_with(previous.x.name, "🚀") and previous.x.name != "🚀" and previous.x.name == x.alias"#
        ),
        rule(
            "m.now",
            "M",
            r#"for x: Public assert ends_with(x.name, ".txt") and x.name != ".txt""#
        ),
        rule("m.size", "M", "assert count(x: Public) == 1"),
    );
    let model = l0_model(&src);
    let mut enc = SmtEncoder::new(&model, 1);
    // Two patterns on one root field, one slot on each side.
    assert_eq!(
        enc.emit_prelude()
            .unwrap()
            .matches("(declare-const text_")
            .count(),
        4
    );
    let worlds = synthesize_models(&model, 1, false, &cfg(1)).unwrap();
    let values = &worlds[0].assignments;
    let decode = |ty, field| {
        let id = values[&attr_sym(ty, field, 0)].parse().unwrap();
        enc.decode_string("M.X", field, id, values).unwrap()
    };
    let previous = siv_ir::ir::previous_type("M.X");
    let old = decode(&previous, "name");
    assert!(old.starts_with('🚀') && old != "🚀");
    assert_eq!(old, decode("M.X", "alias"));
    let now = decode("M.X", "name");
    assert!(now.ends_with(".txt") && now != ".txt");
}

#[test]
fn aggregate_text_filters_shadow_the_outer_variable_only_inside_the_filter() {
    if !require_z3() {
        return;
    }
    // The inner and outer names both need a fresh ID, despite using the
    // same spelling for the variable and attribute.
    let src = format!(
        "metamodel M {{ entity A {{ name: String }} entity B {{ name: String }} }}\n{}",
        rule(
            "m.names",
            "M",
            r#"for x: A assert
            count(x: B where starts_with(x.name, "b") and x.name != "b") > 0
            and starts_with(x.name, "a") and x.name != "a""#
        ),
    );
    let model = l0_model(&src);
    let mut enc = SmtEncoder::new(&model, 1);
    assert_eq!(
        enc.emit_prelude()
            .unwrap()
            .matches("(declare-const text_")
            .count(),
        4
    );
    let worlds = synthesize_models(&model, 1, false, &cfg(1)).unwrap();
    let values = &worlds[0].assignments;
    for (ty, prefix) in [("M.A", "a"), ("M.B", "b")] {
        let id = values[&attr_sym(ty, "name", 0)].parse().unwrap();
        let name = enc.decode_string(ty, "name", id, values).unwrap();
        assert!(name.starts_with(prefix) && name != prefix);
    }
}

#[test]
fn temporal_fusion_probes_prior_membership_and_guard_even_without_a_pair() {
    if !require_z3() {
        return;
    }
    let report = |other: &str| {
        let src = format!(
            "metamodel M {{ entity A {{ n: Int }} entity B {{ n: Int }} subset V of B }}\n\
             temporal {}temporal {}",
            rule("m.first", "M", "for a: previous.A assert previous.a.n > 0"),
            rule("m.second", "M", other),
        );
        let model = l1_model(&src, &[("both", "src.Thing", &["M.A", "M.V"])]);
        analyze_model(&model, VerificationLevel::L1, &cfg(2)).unwrap()
    };
    for (body, kind, subject) in [
        (
            "for b: previous.B assert previous.b.n <= 0",
            FindingKind::DeadBoundClass,
            "previous:app.both",
        ),
        (
            "for b: previous.B when previous.b.n <= 0 assert previous.b.n >= -5",
            FindingKind::DeadAntecedent,
            "m.second @ previous:app.both",
        ),
    ] {
        let r = report(body);
        assert!(
            r.findings.iter().any(|f| f.subject == subject
                && f.kind == kind
                && f.severity == FindingSeverity::Fail
                && f.unsat_core
                    .iter()
                    .any(|x| x == "binder_shared_attrs:app.both")),
            "{r:#?}"
        );
    }
    // No policy requiring a pair. A deletion and an addition are valid witnesses.
    for body in [
        "for b: B assert b.n <= 0",
        "assert count(b: previous.B) <= 1",
    ] {
        let r = report(body);
        assert!(!r.has_failures(false), "{r:#?}");
    }
}

#[test]
fn temporal_class_prohibition_waives_occupancy_on_its_side_only() {
    if !require_z3() {
        return;
    }
    for (domain, other, subject) in [
        ("previous.A", "", "app.both"),
        ("A", "previous.", "previous:app.both"),
    ] {
        let check = |extra: &str| {
            let src = format!(
                "metamodel M {{ entity A {{ n: Int }} entity B {{ n: Int }} subset V of A }}\n\
                 temporal prohibition {}{extra}",
                rule("m.ban", "M", &format!("for a: {domain}")),
            );
            let model = l1_model(&src, &[("both", "src.Thing", &["M.V", "M.B"])]);
            analyze_model(&model, VerificationLevel::L1, &cfg(2)).unwrap()
        };
        let waived = check("");
        assert!(!waived.has_failures(false), "{waived:#?}");
        // Two conditional prohibitions on the opposite side force its class
        // empty without declaring that intention.
        let required = check(&format!(
            "temporal prohibition {}temporal prohibition {}",
            rule(
                "m.low",
                "M",
                &format!("for b: {other}B when {other}b.n < 0")
            ),
            rule(
                "m.high",
                "M",
                &format!("for b: {other}B when {other}b.n >= 0")
            )
        ));
        assert!(
            kinds(&required).contains(&(FindingKind::DeadBoundClass, subject.to_string())),
            "{required:#?}"
        );
    }
}

#[test]
fn baseline_permission_preserves_global_and_shared_class_conflicts() {
    if !require_z3() {
        return;
    }
    let src = shared_level_src("Int").replacen("invariant {", "allow baseline invariant {", 1);
    let model = l1_model(&src, &[("both", "src.Thing", &["M1.A", "M2.B"])]);
    let rep = analyze_model(&model, VerificationLevel::L1, &cfg(2)).unwrap();
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::DeadBoundClass && f.subject == "app.both"),
        "{rep:#?}"
    );

    let global = l0_model(
        r#"
metamodel M { entity A { n: Int } }
rule m.empty on M { summary "empty" docs "d" allow baseline invariant { assert count(a: A) == 0 } }
rule m.required on M { summary "required" docs "d" invariant { assert count(a: A) > 0 } }
"#,
    );
    let rep = analyze_model(&global, VerificationLevel::L0, &cfg(2)).unwrap();
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::GlobalUnsat),
        "{rep:#?}"
    );
}
