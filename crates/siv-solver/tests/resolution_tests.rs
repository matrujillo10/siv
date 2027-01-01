//! Regression tests for the merger and encoder consuming the single name-resolution pass:
//! canonical (span-free) enum literals, hard errors for unresolved relation bindings, explicit
//! handling of exceptions on inactive rules, and encoding errors that are not merge errors.

use siv_ir::ast::{Declaration, ExceptionsDecl, RuleDecl, RulesetDecl, SivFile};
use siv_ir::ir::{ResolvedBinder, ResolvedBinding, ResolvedRelationBinding};
use siv_lang::{parse_file, typecheck_files};
use siv_solver::smt::SmtEncoder;
use siv_solver::{
    MergedModel, SolverConfig, SolverError, VerificationLevel, analyze_model, merge_l0_package,
    merge_l1_project,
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

fn rule(name: &str, mm: &str, body: &str) -> String {
    format!(
        "rule {name} on {mm} {{\n  summary \"s\"\n  docs \"d.md\"\n  invariant {{ {body} }}\n}}\n"
    )
}

fn rules_of(file: &SivFile) -> Vec<RuleDecl> {
    file.declarations
        .iter()
        .filter_map(|d| match d {
            Declaration::Rule(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn binder(bindings: &[(&str, &str, &[&str])], relations: &[(&str, &[&str])]) -> ResolvedBinder {
    ResolvedBinder {
        name: "app".into(),
        bindings: bindings
            .iter()
            .map(|(label, src, targets)| ResolvedBinding {
                qualified_name: Some(format!("app.{label}")),
                source_type: (*src).to_string(),
                filter: None,
                targets: targets.iter().map(|t| (*t).to_string()).collect(),
                exclusions: vec![],
                defined_in: siv_ir::Span::new("binder.siv", 1, 1, 0, 0),
            })
            .collect(),
        relation_bindings: relations
            .iter()
            .map(|(src, targets)| ResolvedRelationBinding {
                source_relation: (*src).to_string(),
                targets: targets.iter().map(|t| (*t).to_string()).collect(),
                defined_in: siv_ir::Span::new("binder.siv", 2, 1, 0, 0),
            })
            .collect(),
        unclassified_policies: vec![],
    }
}

// ---------------------------------------------------------------------------------------------
// M-LANG-9 / M-SOLV-3: enum literals are canonical in the IR; the encoder does no resolution
// ---------------------------------------------------------------------------------------------

#[test]
fn homonymous_enums_in_two_metamodels_encode_without_a_global_lookup() {
    let src = format!(
        "metamodel A {{ enum S {{ X, Y }} entity N {{ s: S }} }}\n\
         metamodel B {{ enum S {{ Z, W, X }} entity N {{ s: S }} }}\n{}{}",
        rule("r.a", "A", "for n: N assert n.s == S.X"),
        rule("r.b", "B", "for n: N assert n.s == S.X"),
    );
    let file = parse_file("t.siv", &src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let model = merge_l0_package(&env, &[file]).expect("merge");
    let mut enc = SmtEncoder::new(&model, 1);
    let mut by_rule = std::collections::BTreeMap::new();
    for r in &model.rules {
        by_rule.insert(r.name.clone(), enc.encode_rule(r).expect("encode"));
    }
    // Variants are indexed in sorted order: `S.X` is index 0 in `A.S` {X, Y} and index 1 in
    // `B.S` {W, X, Z}. The index comes from the literal's own canonical enum, not from whichever
    // `S` a global lookup finds first.
    assert!(by_rule["r.a"].contains("(= attr_A.N_s_0 0)"), "{by_rule:?}");
    assert!(by_rule["r.b"].contains("(= attr_B.N_s_0 1)"), "{by_rule:?}");
}

#[test]
fn homonymous_enums_are_analyzed_end_to_end() {
    if !require_z3() {
        return;
    }
    let src = format!(
        "metamodel A {{ enum S {{ X, Y }} entity N {{ s: S }} }}\n\
         metamodel B {{ enum S {{ Z, X }} entity N {{ s: S }} }}\n{}{}",
        rule("r.a", "A", "for n: N assert n.s != S.Y"),
        rule("r.b", "B", "for n: N assert n.s != S.Z"),
    );
    let file = parse_file("t.siv", &src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let model = merge_l0_package(&env, &[file]).expect("merge");
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let report = analyze_model(&model, VerificationLevel::L0, &cfg).expect("analyze");
    assert!(!report.has_failures(false), "{report:#?}");
}

// ---------------------------------------------------------------------------------------------
// B-SOLV-6: relation bindings
// ---------------------------------------------------------------------------------------------

const REL_SRC: &str = "metamodel M { entity Job { name: String } entity Obj { name: String } \
                       relation Job.purges(Obj) }\n";

fn rel_model(relations: &[(&str, &[&str])]) -> siv_solver::Result<MergedModel> {
    let file = parse_file("t.siv", REL_SRC).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    merge_l1_project(
        &env,
        &rules_of(&file),
        &[],
        None,
        &binder(&[("objs", "src.Object", &["M.Obj"])], relations),
        None,
    )
}

#[test]
fn a_relation_binding_that_names_a_metamodel_but_does_not_resolve_is_an_error() {
    let err = rel_model(&[("M.Job.purgse", &["M.Job.purges"])]).expect_err("typo must not vanish");
    let msg = err.to_string();
    assert!(
        matches!(err, SolverError::MergeError(_)) && msg.contains("M.Job.purgse"),
        "{msg}"
    );
}

#[test]
fn a_raw_extractor_relation_binding_is_still_not_a_rule_relation() {
    // `k8s.Service.fronts` does not start with a declared metamodel: it is a source-side relation
    // the extractors project at runtime, and implies no L1 constraint.
    let model = rel_model(&[("k8s.Service.fronts", &["M.Job.purges"])]).expect("raw source");
    assert!(
        model.bound_relations.is_empty(),
        "{:?}",
        model.bound_relations
    );
}

// ---------------------------------------------------------------------------------------------
// B-SOLV-6: exceptions on a rule the ruleset does not enable
// ---------------------------------------------------------------------------------------------

#[test]
fn inactive_exception_warns_only_during_authoring() {
    if !require_z3() {
        return;
    }
    let mm = format!(
        "metamodel M {{ entity E {{ n: Int }} }}\n{}{}",
        rule("r.on", "M", "for e: E assert e.n > 0"),
        rule("r.off", "M", "for e: E assert e.n < 9"),
    );
    let file = parse_file("t.siv", &mm).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let rs_file = parse_file("rs.siv", "ruleset rs { use r.on }\n").unwrap();
    let Declaration::Ruleset(rs): &Declaration = &rs_file.declarations[0] else {
        panic!("ruleset")
    };
    let rs: &RulesetDecl = rs;
    let exc_file = parse_file(
        "exc.siv",
        "exceptions app {\n  except r.off for app.es because \"legacy\"\n}\n",
    )
    .unwrap();
    let Declaration::Exceptions(exc): &Declaration = &exc_file.declarations[0] else {
        panic!("exceptions")
    };
    let exc: &ExceptionsDecl = exc;
    let model = merge_l1_project(
        &env,
        &rules_of(&file),
        &[],
        Some(rs),
        &binder(&[("es", "src.E", &["M.E"])], &[]),
        Some(exc),
    )
    .expect("an exception on an inactive rule is accepted");
    assert!(model.exceptions.is_empty());
    assert_eq!(model.inactive_exceptions.len(), 1);
    assert_eq!(model.inactive_exceptions[0].rule_name, "r.off");

    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let report = analyze_model(&model, VerificationLevel::L1, &cfg).expect("analyze");
    assert_eq!(report.exceptions_checked, 1);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(
        report.findings[0].kind,
        siv_solver::FindingKind::InactiveException
    );
    assert!(!report.has_failures(false));
    assert!(report.has_failures(true));
    let runtime = siv_solver::analyzer::analyze_runtime_l1(&model, &cfg, None).unwrap();
    assert!(runtime.findings.is_empty());
}

// ---------------------------------------------------------------------------------------------
// B-SOLV-6: encoding errors are not merge errors
// ---------------------------------------------------------------------------------------------

#[test]
fn encoder_failures_are_encoding_errors() {
    let msg = SolverError::Encoding("boom".into()).to_string();
    assert_eq!(msg, "SMT encoding error: boom");
    assert!(!matches!(
        SolverError::Encoding(String::new()),
        SolverError::MergeError(_)
    ));
}

// ---------------------------------------------------------------------------------------------
// B-SOLV-6: an exception guard is resolved by the same pass as rule bodies
// ---------------------------------------------------------------------------------------------

#[test]
fn an_exception_guard_resolves_bare_fields_inside_quantifiers() {
    let mm = format!(
        "metamodel M {{ entity E {{ size: Int }} }}\n{}",
        rule("r.small", "M", "for e: E assert e.size < 9"),
    );
    let file = parse_file("t.siv", &mm).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let exc_file = parse_file(
        "exc.siv",
        "exceptions app {\n  except r.small for app.es when exists c: E where c.size > size because \"not the largest\"\n}\n",
    )
    .unwrap();
    let Declaration::Exceptions(exc): &Declaration = &exc_file.declarations[0] else {
        panic!("exceptions")
    };
    let model = merge_l1_project(
        &env,
        &rules_of(&file),
        &[],
        None,
        &binder(&[("es", "src.E", &["M.E"])], &[]),
        Some(exc),
    )
    .expect("guard with a quantifier over a bare field");
    let guard = model.exceptions[0]
        .when_guard
        .as_ref()
        .expect("the guard is lowered");
    let text = guard.to_string();
    assert!(
        text.contains("size") && text.contains("exists"),
        "bare `size` must be resolved against the excepted object under the quantifier: {text}"
    );
}
