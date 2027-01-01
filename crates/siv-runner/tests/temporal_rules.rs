//! Compare the current-domain temporal front end and the two backends on
//! independently projected, synthetic predecessor/candidate facts.
use siv_ir::ir::ResolvedBinder;
use siv_ir::verdict::VerdictStatus;
use siv_lang::{parse_file, typecheck_files};
use siv_runner::temporal::link_previous_projection;
use siv_runner::{eval_declarative_rule, project_binder_to_sqlite};
use siv_solver::smt::{SmtEncoder, attr_sym, in_sym};
use siv_solver::z3::{SatStatus, Z3Session};
use siv_solver::{MergedModel, SolverConfig, merge_l0_package};
use siv_store::{FactStore, ingest_jsonl};
use std::io::Cursor;

fn compile(prefix: &str, body: &str) -> Result<MergedModel, String> {
    let (domain, body) = body
        .strip_prefix("old:")
        .map(|t| ("previous.Function", t))
        .unwrap_or(("Function", body));
    let src = format!(
        r#"
metamodel Code {{
  entity Function {{ complexity: Int annotation?: String units?: Int }}
}}
{prefix}rule code.ratchet on Code {{
  summary "Limit rising complexity"
  docs "docs/complexity.md"
  invariant {{ for f: {domain} {body} }}
}}
"#
    );
    let file = parse_file("history.siv", &src).map_err(|e| e.to_string())?;
    let env = typecheck_files(std::slice::from_ref(&file)).map_err(|e| e.to_string())?;
    merge_l0_package(&env, &[file]).map_err(|e| e.to_string())
}

fn projected(model: &MergedModel, id: &str, n: i64, line: usize) -> FactStore {
    let mut store = FactStore::open_in_memory().unwrap();
    let fact = serde_json::json!({"kind":"entity","type":"Code.Function","id":id,"attrs":{"complexity":n},"source_file":"code.py","line":line});
    ingest_jsonl(&mut store, Cursor::new(fact.to_string()), "code", "input").unwrap();
    let binder = ResolvedBinder {
        name: "direct".into(),
        bindings: vec![],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };
    let result = project_binder_to_sqlite(&mut store, &model.env, &binder).unwrap();
    assert!(result.data_quality_errors.is_empty());
    store
}

fn run_sql(model: &MergedModel, previous: i64, current: i64, modified: Option<bool>) -> bool {
    // A matched pair has distinct IDs. Reusing an ID without a declared
    // correspondence models deletion followed by addition.
    let old_id = if modified.is_some() { "before" } else { "now" };
    let old = projected(model, old_id, previous, 1);
    let mut now = projected(model, "now", current, 24);
    let pairs = modified.map(|change| ("now", old_id, change));
    link_previous_projection(&mut now, &old, &model.env, pairs).unwrap();
    let db = now.connection();
    let v = eval_declarative_rule(db, model, &model.rules[0], "rule").unwrap();
    assert!(
        matches!(v.status, VerdictStatus::Pass | VerdictStatus::Fail),
        "{v:?}"
    );
    v.status == VerdictStatus::Pass
}

fn run_smt(model: &MergedModel, previous: i64, current: i64, modified: Option<bool>) -> bool {
    let cfg = SolverConfig {
        scope: if modified.is_some() { 1 } else { 2 },
        ..SolverConfig::default()
    };
    let mut enc = SmtEncoder::new(model, cfg.scope);
    let mut z = Z3Session::start(&cfg).unwrap();
    z.send(&enc.emit_prelude().unwrap()).unwrap();
    z.send(&format!("(assert {})\n(assert (= {} {current}))\n(assert (= paired_0 {}))\n(assert (= modified_0 {}))\n",
        in_sym("Code.Function",0),attr_sym("Code.Function","complexity",0),modified.is_some(),modified.unwrap_or(false))).unwrap();
    let old_slot = usize::from(modified.is_none());
    z.send(&format!(
        "(assert {})\n(assert (= {} {previous}))\n",
        in_sym("previous:Code.Function", old_slot),
        attr_sym("previous:Code.Function", "complexity", old_slot)
    ))
    .unwrap();
    if modified.is_none() {
        z.send(&format!(
            "(assert (not {}))\n(assert (not {}))\n",
            in_sym("Code.Function", 1),
            in_sym("previous:Code.Function", 0)
        ))
        .unwrap();
    }
    assert_eq!(z.check_sat().unwrap(), SatStatus::Sat);
    z.send(&format!(
        "(assert {})\n",
        enc.encode_rule(&model.rules[0]).unwrap()
    ))
    .unwrap();
    match z.check_sat().unwrap() {
        SatStatus::Sat => true,
        SatStatus::Unsat => false,
        SatStatus::Unknown => panic!("inconclusive"),
    }
}

#[test]
fn previous_attributes_need_a_positive_existence_guard_on_the_same_variable() {
    for bad in [
        "assert f.complexity <= previous.f.complexity",
        "when exists(f) assert f.complexity <= previous.f.complexity",
        "when modified(f) assert f.complexity <= previous.f.complexity",
        "assert sum(previous.f.complexity for f: Function) >= 0",
        "when exists(previous.f) assert sum(previous.f.complexity for f: Function) >= 0",
        "when not exists(previous.f) assert f.complexity <= previous.f.complexity",
        "assert exists(previous.f) or f.complexity <= previous.f.complexity",
        "when exists(previous.f) assert exists f: Function where f.complexity <= previous.f.complexity",
    ] {
        let err = compile("temporal ", bad).unwrap_err();
        assert!(err.contains("guard previous.f.complexity"), "{bad}: {err}");
    }
    for bad in [
        "old:assert f.complexity < 5",
        "old:when exists(previous.f) assert f.complexity < 5",
        "old:when not exists(f) assert f.complexity < 5",
    ] {
        assert!(
            compile("temporal ", bad)
                .unwrap_err()
                .contains("guard a current field"),
            "{bad}"
        );
    }
    for ordinary in [
        "assert modified(f)",
        "assert exists(previous.f)",
        "assert f.complexity <= previous.f.complexity",
    ] {
        assert!(compile("", ordinary).is_err(), "{ordinary}");
    }
    compile(
        "temporal ",
        "assert exists(previous.f) and f.complexity <= previous.f.complexity",
    )
    .unwrap();
}

#[test]
fn relation_to_the_previous_version_is_explicit_and_both_engines_agree() {
    let check = |body: &str, cases: &[(i64, i64, Option<bool>, bool)]| {
        let model = compile("temporal ", body).unwrap();
        for &(old, new, changed, expected) in cases {
            assert_eq!(
                run_sql(&model, old, new, changed),
                expected,
                "{old} → {new}, {changed:?}"
            );
            if std::env::var("SIV_SKIP_Z3").as_deref() != Ok("1") {
                assert_eq!(
                    run_smt(&model, old, new, changed),
                    expected,
                    "{old} → {new}, {changed:?}"
                );
            }
        }
    };
    check(
        "old:assert not deleted(f)",
        &[(12, 13, None, false), (12, 12, Some(false), true)],
    );
    check(
        "old:assert previous.f.complexity == 12",
        &[(12, 13, None, true), (11, 12, None, false)],
    );
    check(
        "old:when exists(f) assert f.complexity <= previous.f.complexity",
        &[
            (12, 13, None, true),
            (12, 13, Some(true), false),
            (12, 12, Some(false), true),
        ],
    );
    check(
        "old:assert not modified(f)",
        &[(12, 13, None, true), (12, 13, Some(true), false)],
    );
    check(
        "assert not added(f)",
        &[(12, 12, None, false), (13, 13, Some(false), true)],
    );
    check(
        "assert count(h: previous.Function) == 1 and sum(previous.h.complexity for h: previous.Function) == 12",
        &[
            (12, 13, None, true),
            (12, 13, Some(true), true),
            (11, 13, None, false),
        ],
    );
    check(
        "assert exists h: previous.Function where previous.h.complexity == 12",
        &[(12, 13, None, true), (11, 13, Some(true), false)],
    );
    check(
        "when exists(previous.f) assert f.complexity <= 10 or f.complexity <= previous.f.complexity",
        &[
            (12, 12, Some(false), true),
            (12, 11, Some(true), true),
            (12, 13, Some(true), false),
            (10, 13, Some(true), false),
            (7, 10, Some(true), true),
            (10, 13, None, true),
        ],
    );
    check(
        "assert not modified(f)",
        &[
            (12, 12, Some(false), true),
            (12, 12, Some(true), false),
            (12, 12, None, true),
        ],
    );
    check(
        "assert exists(previous.f)",
        &[(12, 12, None, false), (12, 12, Some(true), true)],
    );
}

#[test]
fn missing_or_invalid_snapshots_cannot_leave_a_warm_temporal_verdict() {
    let m = compile("temporal ", "assert exists(previous.f)").unwrap();
    let old = projected(&m, "old", 12, 1);
    let mut now = projected(&m, "now", 12, 6);
    let check =
        |store: &FactStore| eval_declarative_rule(store.connection(), &m, &m.rules[0], "rule");
    assert!(check(&now).is_err());
    for bad in [
        vec![("missing", "old", false)],
        vec![("now", "missing", false)],
        vec![("now", "old", true), ("now", "old", true)],
    ] {
        link_previous_projection(&mut now, &old, &m.env, [("now", "old", false)]).unwrap();
        assert_eq!(check(&now).unwrap().status, VerdictStatus::Pass);
        assert!(link_previous_projection(&mut now, &old, &m.env, bad).is_err());
        assert!(check(&now).is_err());
    }
}

#[test]
fn previous_attributes_share_one_witness_without_replaying_current_policy() {
    if std::env::var("SIV_SKIP_Z3").as_deref() == Ok("1") {
        return;
    }
    let check = |body: &str| {
        let s = format!(
            r#"
metamodel Code {{ entity Function {{ complexity: Int }} }}
rule code.limit on Code {{
    summary "Current limit" docs "docs/current"
    invariant {{ for f: Function assert f.complexity <= 10 }}
}}
temporal rule code.ratchet on Code {{
    summary "Previous debt" docs "docs/debt"
    invariant {{ for f: Function when exists(previous.f) assert previous.f.complexity == 12 }}
}}
temporal rule code.second on Code {{
    summary "Compose" docs "docs/compose"
    invariant {{ for f: Function when exists(previous.f) assert {body} }}
}}"#
        );
        let file = parse_file("composition.siv", &s).unwrap();
        let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
        let m = merge_l0_package(&env, &[file]).unwrap();
        siv_solver::analyze_model(
            &m,
            siv_solver::VerificationLevel::L1,
            &SolverConfig {
                scope: 2,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let valid = check("f.complexity < previous.f.complexity");
    assert!(!valid.has_failures(false), "{valid:?}");
    let invalid = check("previous.f.complexity < 12");
    assert!(invalid.has_failures(false), "{invalid:?}");
}

#[test]
fn deletion_evidence_uses_the_old_location_even_if_the_id_was_reused() {
    let m = compile("temporal ", "old:assert exists(f)").unwrap();
    let old = projected(&m, "reused", 10, 1);
    let mut now = projected(&m, "reused", 15, 20);
    link_previous_projection(&mut now, &old, &m.env, []).unwrap();
    let v = eval_declarative_rule(now.connection(), &m, &m.rules[0], "rule").unwrap();
    assert_eq!(v.findings.len(), 1);
    assert_eq!(v.findings[0].line, 1);
    assert_eq!(v.findings[0].entity_id, "reused");
}

#[test]
fn mixed_tuples_keep_snapshot_and_location_in_declaration_order() {
    for (domain, sides, line) in [
        (
            "old: previous.Function, now: Function",
            ["previous", "current"],
            4,
        ),
        (
            "now: Function, old: previous.Function",
            ["current", "previous"],
            23,
        ),
    ] {
        let source = format!(
            r#"metamodel Code {{ entity Function {{ complexity: Int }} }}
            temporal rule code.compare on Code {{
                summary "Compare" docs "d"
                invariant {{ for {domain} assert now.complexity <= previous.old.complexity }}
            }}"#
        );
        let file = parse_file("history.siv", &source).unwrap();
        let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
        let m = merge_l0_package(&env, &[file]).unwrap();
        let old = projected(&m, "reused", 1, 4);
        let mut now = projected(&m, "reused", 2, 23);
        link_previous_projection(&mut now, &old, &m.env, []).unwrap();
        let result = eval_declarative_rule(now.connection(), &m, &m.rules[0], "compare").unwrap();
        let [f] = result.findings.as_slice() else {
            panic!("{result:?}")
        };
        assert_eq!(f.line, line);
        assert_eq!(f.tuple, ["reused", "reused"]);
        let finding = serde_json::to_value(f).unwrap();
        assert_eq!(finding["tuple_snapshots"], serde_json::json!(sides));
    }
}

#[test]
fn a_previous_aggregate_only_skips_an_absent_value_on_its_own_row() {
    compile(
        "temporal ",
        "assert sum(previous.h.units for h: previous.Function) >= 0",
    )
    .unwrap();
    let bad = "when exists(previous.f) assert sum(previous.h.units + previous.f.units for h: previous.Function) >= 0";
    let error = compile("temporal ", bad).unwrap_err();
    assert!(error.contains("has(previous.f.units)"), "{error}");
    compile(
        "temporal ",
        &bad.replace(" assert", " and has(previous.f.units) assert"),
    )
    .unwrap();
}

#[test]
fn temporal_links_compare_every_projected_root_but_allow_subset_changes() {
    let file = parse_file("types.siv", "metamodel Code { entity Function { complexity: Int } entity Method { complexity: Int } subset Public of Function }").unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let m = merge_l0_package(&env, &[file]).unwrap();
    let mut now = projected(&m, "now", 3, 42);
    let old = projected(&m, "old", 4, 21);
    let link =
        |now: &mut FactStore| link_previous_projection(now, &old, &m.env, [("now", "old", true)]);
    now.connection()
        .execute("INSERT INTO mm_members VALUES('Code.Public','now')", [])
        .unwrap();
    link(&mut now).unwrap();
    old.connection()
        .execute("INSERT INTO mm_members VALUES('Code.Method','old')", [])
        .unwrap();
    for step in ["extra root", "changed root"] {
        let err = link(&mut now).unwrap_err();
        let text = err.to_string();
        assert!(
            matches!(err, siv_runner::RunnerError::DataQuality(_)),
            "{step}: {err}"
        );
        assert!(
            text.contains("different base types")
                && text.contains("Code.Method")
                && text.contains("Code.Function"),
            "{step}: {text}"
        );
        let count = now
            .connection()
            .query_row(
                "SELECT count(*) FROM temp.sqlite_schema WHERE name='mm_temporal_pairs'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        old.connection()
            .execute(
                "DELETE FROM mm_members WHERE canonical_type='Code.Function'",
                [],
            )
            .unwrap();
    }
}

#[test]
fn single_snapshot_backend_input_cannot_stand_in_for_a_temporal_rule() {
    use siv_runner::{RuleSubject, RunnerError, build_least_privilege_input};
    let model = compile("temporal ", "old:assert not deleted(f)").unwrap();
    let current = projected(&model, "now", 8, 1);
    let build = |rule| {
        build_least_privilege_input(current.connection(), rule, &model.env, Default::default())
    };
    assert!(matches!(
        build(RuleSubject::Formal(&model.rules[0])),
        Err(RunnerError::TemporalBackendInput(rule)) if rule == "code.ratchet"
    ));
    // A separate opaque rule may still use this metamodel's current facts.
    let input = build(RuleSubject::Opaque {
        name: "code.other",
        metamodels: &["Code".into()],
    })
    .unwrap();
    assert_eq!(input.entities.len(), 1);
}
