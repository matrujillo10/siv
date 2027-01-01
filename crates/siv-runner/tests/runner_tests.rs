use siv_ir::ast::{Declaration, Expr, OpaqueRuleDecl, RuleDecl};
use siv_ir::verdict::{
    BackendVerdict, CoverageKind, DisagreementKind, ExitCode, L2Tier, Regime, VerdictStatus,
};
use siv_runner::{
    InvariantMeta, aggregate_verdicts, build_guarantee_report, eval_declarative_rule,
    project_binder_to_sqlite,
};
use siv_solver::{merge_l0_package, merge_l1_project};
use siv_store::{FactStore, ingest_jsonl};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::PathBuf;

fn run_golden_on_jsonl(jsonl: &str) -> (siv_ir::verdict::GuaranteeReport, ExitCode) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/golden-set/project");
    let project = siv_pkg::load_project(&root).unwrap();

    let mut all_rules: Vec<RuleDecl> = Vec::new();
    let mut all_opaques: Vec<OpaqueRuleDecl> = Vec::new();
    let mut meta_map: BTreeMap<String, InvariantMeta> = BTreeMap::new();
    for rs in project.rulesets.values() {
        for f in &rs.files {
            for d in &f.declarations {
                match d {
                    Declaration::Rule(r) => {
                        let name = r.name.as_dotted();
                        meta_map.insert(
                            name.clone(),
                            InvariantMeta {
                                rule: name,
                                summary: r.summary.clone(),
                                docs: r.docs.clone(),
                                docs_package: None,
                                opaque: false,
                            },
                        );
                        all_rules.push(r.clone());
                    }
                    Declaration::OpaqueRule(o) => all_opaques.push(o.clone()),
                    _ => {}
                }
            }
        }
    }

    let merged = merge_l1_project(
        &project.type_env,
        &all_rules,
        &all_opaques,
        project.ruleset.as_ref(),
        &project.resolved_binder,
        project.exceptions.as_ref(),
    )
    .unwrap();

    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(jsonl), "test", "facts.jsonl").unwrap();
    let proj =
        project_binder_to_sqlite(&mut store, &project.type_env, &project.resolved_binder).unwrap();

    let mut metas = Vec::new();
    let mut bvs = Vec::new();
    for rule in &merged.rules {
        let meta = meta_map.get(&rule.name).unwrap().clone();
        bvs.push(eval_declarative_rule(store.connection(), &merged, rule, &meta.summary).unwrap());
        metas.push(meta);
    }
    let verdicts = aggregate_verdicts(&metas, &bvs);
    build_guarantee_report("acme_billing".into(), verdicts, vec![], proj.unclassified)
}

#[test]
fn golden_set_compliant_facts_pass_including_overrides_and_explicit_purge_eligibility() {
    let jsonl = r#"
{"kind":"entity","id":"tbl:invoices","type":"sql.Table","attrs":{"name":"invoices","schema":"public","rls_enabled":false,"rls_forced":false,"has_primary_key":true},"source_file":"db/001.sql","line":3}
{"kind":"entity","id":"col:invoices.org_id","type":"sql.Column","attrs":{"name":"org_id","data_type":"text","nullable":false,"has_default":false,"primary_key":false,"unique":false,"indexed":true},"source_file":"db/001.sql","line":4}
{"kind":"relation","name":"sql.Table.columns","from":"tbl:invoices","to":"col:invoices.org_id","source_file":"db/001.sql","line":4}
{"kind":"entity","id":"tbl:global_currencies","type":"sql.Table","attrs":{"name":"global_currencies","schema":"public","rls_enabled":false,"rls_forced":false,"has_primary_key":true},"source_file":"db/002.sql","line":1}
{"kind":"entity","id":"obj:inv_2020","type":"storage.BucketObject","attrs":{"prefix":"invoices/","path":"invoices/2020.pdf","status":"ExpiredRetention"},"source_file":"s3/bucket.json","line":10}
{"kind":"entity","id":"job:nightly_purge","type":"StorageAsset.PurgeJob","attrs":{"name":"nightly_purge"},"source_file":"jobs/purge.py","line":12}
{"kind":"relation","name":"StorageAsset.PurgeJob.purges","from":"job:nightly_purge","to":"obj:inv_2020","source_file":"jobs/purge.py","line":18}
{"kind":"entity","id":"svc:worker","type":"topology.Deployment","attrs":{"name":"billing-worker","tier":"worker","timeout_ms":1000},"source_file":"topology/worker.json","line":1}
{"kind":"entity","id":"svc:gw","type":"topology.Service","attrs":{"name":"api-gw","tier":"gateway","timeout_ms":3000},"source_file":"topology/gateway.json","line":1}
{"kind":"entity","id":"svc:ingress","type":"topology.Ingress","attrs":{"name":"edge","timeout_ms":10000},"source_file":"topology/ingress.json","line":1}
{"kind":"relation","name":"topology.Service.fronts","from":"svc:gw","to":"svc:worker","source_file":"topology/gateway.json","line":5}
{"kind":"relation","name":"topology.Ingress.exposes","from":"svc:ingress","to":"svc:gw","source_file":"topology/ingress.json","line":4}
"#;
    let (report, code) = run_golden_on_jsonl(jsonl);
    assert_eq!(code, ExitCode::Pass, "report: {report:#?}");
    assert_eq!(report.passed, 4);
    assert_eq!(report.failed, 0);
    assert!(report.unclassified.is_empty());
}

#[test]
fn golden_set_catches_missing_org_id_active_delete_and_inverted_timeout() {
    let jsonl = r#"
{"kind":"entity","id":"tbl:orders","type":"sql.Table","attrs":{"name":"orders","schema":"public","rls_enabled":false,"rls_forced":false,"has_primary_key":true},"source_file":"db/003.sql","line":5}
{"kind":"entity","id":"obj:inv_active","type":"storage.BucketObject","attrs":{"prefix":"invoices/","path":"invoices/2026.pdf","status":"Active"},"source_file":"s3/bucket.json","line":22}
{"kind":"entity","id":"job:bad_purge","type":"StorageAsset.PurgeJob","attrs":{"name":"bad_purge"},"source_file":"jobs/bad.py","line":9}
{"kind":"relation","name":"StorageAsset.PurgeJob.purges","from":"job:bad_purge","to":"obj:inv_active","source_file":"jobs/bad.py","line":14}
{"kind":"entity","id":"svc:worker","type":"topology.Deployment","attrs":{"name":"billing-worker","tier":"worker","timeout_ms":5000},"source_file":"topology/worker.json","line":1}
{"kind":"entity","id":"svc:gw","type":"topology.Service","attrs":{"name":"api-gw","tier":"gateway","timeout_ms":3000},"source_file":"topology/gateway.json","line":1}
{"kind":"entity","id":"svc:ingress","type":"topology.Ingress","attrs":{"name":"edge","timeout_ms":10000},"source_file":"topology/ingress.json","line":1}
{"kind":"relation","name":"topology.Service.fronts","from":"svc:gw","to":"svc:worker","source_file":"topology/gateway.json","line":5}
{"kind":"relation","name":"topology.Ingress.exposes","from":"svc:ingress","to":"svc:gw","source_file":"topology/ingress.json","line":4}
"#;
    let (report, code) = run_golden_on_jsonl(jsonl);
    assert_eq!(code, ExitCode::Fail);
    assert_eq!(report.failed, 3);
    let failed_rules: Vec<&str> = report
        .verdicts
        .iter()
        .filter(|v| v.status == VerdictStatus::Fail)
        .map(|v| v.rule.as_str())
        .collect();
    assert!(failed_rules.contains(&"multi_tenant.require_column"));
    assert!(failed_rules.contains(&"multi_tenant.no_physical_delete"));
    assert!(failed_rules.contains(&"timeout_chain.ordered"));
}

#[test]
fn golden_set_eligibility_applies_only_to_expired_records_and_purge_is_still_required() {
    let records = r#"
{"kind":"entity","id":"expired","type":"storage.BucketObject","attrs":{"prefix":"invoices/","path":"invoices/a.pdf","status":"ExpiredRetention"},"source_file":"objects.json","line":1}
{"kind":"entity","id":"active","type":"storage.BucketObject","attrs":{"prefix":"invoices/","path":"invoices/b.pdf","status":"Active"},"source_file":"objects.json","line":2}
{"kind":"entity","id":"job","type":"StorageAsset.PurgeJob","attrs":{"name":"purge"},"source_file":"jobs.py","line":3}
"#;
    let (report, code) = run_golden_on_jsonl(records);
    assert_eq!(code, ExitCode::Fail, "{report:#?}");
    assert_eq!(report.failed, 1);
    assert!(
        report
            .verdicts
            .iter()
            .any(|v| v.rule == "retention.purge_expired" && v.status == VerdictStatus::Fail)
    );

    let edges = r#"
{"kind":"relation","name":"StorageAsset.PurgeJob.purges","from":"job","to":"expired","source_file":"jobs.py","line":4}
{"kind":"relation","name":"StorageAsset.PurgeJob.purges","from":"job","to":"active","source_file":"jobs.py","line":5}
"#;
    let (report, code) = run_golden_on_jsonl(&format!("{records}{edges}"));
    assert_eq!(code, ExitCode::Fail, "{report:#?}");
    assert_eq!(report.failed, 1);
    let failed = report
        .verdicts
        .iter()
        .find(|v| v.status == VerdictStatus::Fail)
        .unwrap();
    assert_eq!(failed.rule, "multi_tenant.no_physical_delete");
    assert_eq!(failed.findings.len(), 1);
    assert_eq!(failed.findings[0].tuple, ["job", "active"]);
}

#[test]
fn unclassified_table_returns_exit_code_2() {
    let jsonl = r#"
{"kind":"entity","id":"tbl:analytics_events","type":"sql.Table","attrs":{"name":"events","schema":"analytics","rls_enabled":false,"rls_forced":false,"has_primary_key":true},"source_file":"db/analytics.sql","line":7}
"#;
    let (report, code) = run_golden_on_jsonl(jsonl);
    assert_eq!(code, ExitCode::NoEvidence);
    assert_eq!(report.unclassified.len(), 1);
    assert_eq!(report.unclassified[0].entity_id, "tbl:analytics_events");
}

#[test]
fn sqlite_with_recursive_evaluates_acyclic_and_reaches_avoiding() {
    let src = r#"
metamodel Sys {
  entity Node { name: String }
  subset Public of Node
  subset Pii of Node
  subset Auth of Node
  relation Node.calls(Node)
}
rule sys.no_cycles on Sys {
  summary "No call cycles"
  docs "d1.md"
  invariant { assert acyclic(calls) }
}
rule sys.must_auth on Sys {
  summary "Public cannot reach PII without Auth"
  docs "d2.md"
  invariant {
    for p: Public, s: Pii
    forbid p.reaches(s, via: calls, avoiding: Auth)
  }
}
"#;
    let file = siv_lang::parse_file("sys.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();

    // Case 1: cycle a -> b -> a AND public -> mid -> pii (no Auth)
    let jsonl = r#"
{"kind":"entity","id":"n:pub","type":"Sys.Public","attrs":{"name":"pub"},"source_file":"app.py","line":1}
{"kind":"entity","id":"n:mid","type":"Sys.Node","attrs":{"name":"mid"},"source_file":"app.py","line":2}
{"kind":"entity","id":"n:pii","type":"Sys.Pii","attrs":{"name":"pii"},"source_file":"app.py","line":3}
{"kind":"relation","name":"Sys.Node.calls","from":"n:pub","to":"n:mid","source_file":"app.py","line":4}
{"kind":"relation","name":"Sys.Node.calls","from":"n:mid","to":"n:pii","source_file":"app.py","line":5}
{"kind":"relation","name":"Sys.Node.calls","from":"n:mid","to":"n:pub","source_file":"app.py","line":6}
"#;
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(jsonl), "test", "g").unwrap();
    let empty_binder = siv_ir::ir::ResolvedBinder {
        name: "empty".into(),
        bindings: vec![],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };
    project_binder_to_sqlite(&mut store, &env, &empty_binder).unwrap();

    let v_cyc =
        eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "No cycles").unwrap();
    assert_eq!(v_cyc.status, VerdictStatus::Fail);
    let v_auth =
        eval_declarative_rule(store.connection(), &merged, &merged.rules[1], "Must auth").unwrap();
    assert_eq!(v_auth.status, VerdictStatus::Fail);
}

#[test]
fn aggregator_detects_static_blind_spot_and_blocking_no_evidence() {
    let metas = vec![
        InvariantMeta {
            rule: "r.n_plus_one".into(),
            summary: "No N+1".into(),
            docs: "d.md".into(),
            docs_package: None,
            opaque: false,
        },
        InvariantMeta {
            rule: "r.tx_atomic".into(),
            summary: "Atomic tx".into(),
            docs: "d2.md".into(),
            docs_package: None,
            opaque: false,
        },
    ];
    let bvs = vec![
        BackendVerdict {
            backend_id: "static".into(),
            rule: "r.n_plus_one".into(),
            regime: Regime::SoundyStatic,
            l2_tier: L2Tier::Differential,
            status: VerdictStatus::Pass,
            blocking_no_evidence: false,
            findings: vec![],
            error: None,
            blind_spots: vec!["dynamic ORM queries".into()],
            entities_evaluated: Some(1),
            coverage_kind: CoverageKind::Entities,
        },
        BackendVerdict {
            backend_id: "dynamic".into(),
            rule: "r.n_plus_one".into(),
            regime: Regime::Dynamic,
            l2_tier: L2Tier::Empirical,
            status: VerdictStatus::Fail,
            blocking_no_evidence: false,
            findings: vec![],
            error: None,
            blind_spots: vec![],
            entities_evaluated: Some(1),
            coverage_kind: CoverageKind::Entities,
        },
        BackendVerdict {
            backend_id: "dyn_tx".into(),
            rule: "r.tx_atomic".into(),
            regime: Regime::Dynamic,
            l2_tier: L2Tier::Empirical,
            status: VerdictStatus::NoEvidence,
            blocking_no_evidence: true,
            findings: vec![],
            error: None,
            blind_spots: vec![],
            entities_evaluated: Some(0),
            coverage_kind: CoverageKind::Entities,
        },
    ];

    let consolidated = aggregate_verdicts(&metas, &bvs);
    assert_eq!(consolidated[0].status, VerdictStatus::Fail);
    assert_eq!(consolidated[0].disagreements.len(), 1);
    assert_eq!(
        consolidated[0].disagreements[0].kind,
        DisagreementKind::StaticBlindSpot
    );
    assert_eq!(consolidated[1].status, VerdictStatus::NoEvidence);
    assert!(consolidated[1].blocking_no_evidence);

    // If only r.tx_atomic runs -> blocking NO_EVIDENCE yields exit code 2
    let (_, code_ne) =
        build_guarantee_report("p".into(), vec![consolidated[1].clone()], vec![], vec![]);
    assert_eq!(code_ne, ExitCode::NoEvidence);
}

#[test]
fn aggregator_records_per_backend_tiers_and_the_opaque_flag() {
    let metas = vec![
        InvariantMeta {
            rule: "r.formal".into(),
            summary: "s".into(),
            docs: "d.md".into(),
            docs_package: None,
            opaque: false,
        },
        InvariantMeta {
            rule: "r.opaque_idle".into(),
            summary: "s".into(),
            docs: "d.md".into(),
            docs_package: None,
            opaque: true,
        },
    ];
    let bv = |id: &str, tier: L2Tier, spots: Vec<String>, n: Option<usize>| BackendVerdict {
        backend_id: id.into(),
        rule: "r.formal".into(),
        regime: Regime::ExactStatic,
        l2_tier: tier,
        status: VerdictStatus::Pass,
        blocking_no_evidence: false,
        findings: vec![],
        error: None,
        blind_spots: spots,
        entities_evaluated: n,
        coverage_kind: if n.is_some() {
            CoverageKind::Entities
        } else {
            CoverageKind::Unknown
        },
    };
    let consolidated = aggregate_verdicts(
        &metas,
        &[
            bv(
                "declarative:r.formal",
                L2Tier::DeclarativeExact,
                vec![],
                Some(4),
            ),
            bv("wasm", L2Tier::Empirical, vec!["no IO".into()], None),
        ],
    );
    let formal = &consolidated[0];
    assert!(!formal.opaque);
    assert_eq!(formal.l2_tier, Some(L2Tier::Empirical));
    let ids: Vec<_> = formal
        .backends
        .iter()
        .map(|b| (b.backend_id.as_str(), b.l2_tier))
        .collect();
    assert_eq!(
        ids,
        [
            ("declarative:r.formal", L2Tier::DeclarativeExact),
            ("wasm", L2Tier::Empirical)
        ]
    );
    assert_eq!(formal.backends[0].entities_evaluated, Some(4));
    assert_eq!(formal.backends[1].blind_spots, ["no IO"]);

    // An opaque rule nobody evaluates: flagged opaque, no Back-end listed, blocking NO_EVIDENCE.
    let idle = &consolidated[1];
    assert!(idle.opaque && idle.backends.is_empty());
    assert_eq!(idle.status, VerdictStatus::NoEvidence);
    assert!(idle.blocking_no_evidence);

    // The report starts with an explicit L1 `not_run` and no extractors until `run_project` fills them.
    let (report, _) = build_guarantee_report("p".into(), consolidated, vec![], vec![]);
    assert_eq!(report.l1.status, siv_ir::verdict::L1State::NotRun);
    assert!(report.extractors.is_empty());
}

#[test]
fn coverage_counts_only_explicit_subjects_before_a_universal_assertion() {
    let src = r#"
metamodel M {
  entity Job { cost: Int }
  entity Limit { cap: Int }
}
rule job.limited on M {
  summary "Respect all limits" docs "limits.md"
  invariant { for j: Job assert forall l: Limit where j.cost <= l.cap }
}
"#;
    let file = siv_lang::parse_file("job.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    for limits in [0, 1, 3] {
        let mut jsonl = String::from(
            r#"{"kind":"entity","id":"j","type":"M.Job","attrs":{"cost":12},"source_file":"job.json","line":1}"#,
        );
        for i in 0..limits {
            jsonl.push('\n');
            jsonl.push_str(&format!(
                r#"{{"kind":"entity","id":"l{i}","type":"M.Limit","attrs":{{"cap":10}},"source_file":"limits.json","line":1}}"#
            ));
        }
        let mut store = FactStore::open_in_memory().unwrap();
        ingest_jsonl(&mut store, Cursor::new(jsonl), "test", "f").unwrap();
        project_binder_to_sqlite(&mut store, &env, &empty_binder()).unwrap();
        let v = eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
        assert_eq!(v.entities_evaluated, Some(1), "{limits} limits");
        assert_eq!(v.coverage_kind, CoverageKind::Entities);
        assert_eq!(v.findings.len(), usize::from(limits > 0));
        if limits > 0 {
            assert_eq!(v.findings[0].tuple, ["j"]);
        }
    }
}

#[test]
fn coverage_counts_tuple_domain_and_when_guard_not_type_union() {
    let src = r#"
metamodel Sys {
  enum State { Active, Expired }
  entity Op { name: String }
  entity Rec { state: State }
  relation Op.deletes(Rec)
}
rule sys.no_delete on Sys {
  summary "No op may delete a record"
  docs "d1.md"
  invariant {
    for op: Op, rec: Rec
    forbid op.deletes(rec)
  }
}
rule sys.expired_only on Sys {
  summary "Only fires on expired records"
  docs "d2.md"
  invariant {
    for rec: Rec
    when rec.state == State.Expired
    assert rec.state == State.Expired
  }
}
rule sys.no_delete_bare on Sys {
  summary "Semantically identical to no_delete, without top-level for"
  docs "d3.md"
  invariant {
    assert not exists op: Op, rec: Rec where op.deletes(rec)
  }
}
rule sys.has_active on Sys {
  summary "At least one active record exists"
  docs "d4.md"
  invariant {
    assert exists rec: Rec where rec.state == State.Active
  }
}
"#;
    let file = siv_lang::parse_file("sys.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();

    // 2 Active Recs, 0 Ops, 0 Expired Recs -> the first 3 have zero or no counts.
    // top-level existential `sys.has_active` has 2 witnesses and stays PASS!
    let jsonl = concat!(
        "{\"kind\":\"entity\",\"id\":\"r1\",\"type\":\"Sys.Rec\",\"attrs\":{\"state\":\"Active\"},\"source_file\":\"a.py\",\"line\":1}\n",
        "{\"kind\":\"entity\",\"id\":\"r2\",\"type\":\"Sys.Rec\",\"attrs\":{\"state\":\"Active\"},\"source_file\":\"a.py\",\"line\":2}\n",
    );
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(jsonl), "test", "f").unwrap();
    let empty_binder = empty_binder();
    project_binder_to_sqlite(&mut store, &env, &empty_binder).unwrap();

    let v_multi =
        eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
    assert_eq!(v_multi.status, VerdictStatus::Pass);
    assert_eq!(
        v_multi.entities_evaluated,
        Some(0),
        "multi-variable rule with 0 Ops must report 0 evaluated tuples, not union count 2"
    );

    let v_when = eval_declarative_rule(store.connection(), &merged, &merged.rules[1], "s").unwrap();
    assert_eq!(v_when.status, VerdictStatus::Pass);
    assert_eq!(
        v_when.entities_evaluated,
        Some(0),
        "rule whose when-guard matches 0 records must report 0 evaluated tuples"
    );

    let v_bare = eval_declarative_rule(store.connection(), &merged, &merged.rules[2], "s").unwrap();
    assert_eq!(v_bare.status, VerdictStatus::Pass);
    assert_eq!(
        v_bare.entities_evaluated, None,
        "bare invariant without top-level Forall must report unknown coverage (None)"
    );

    let v_exists =
        eval_declarative_rule(store.connection(), &merged, &merged.rules[3], "s").unwrap();
    assert_eq!(v_exists.status, VerdictStatus::Pass);
    assert_eq!(
        v_exists.entities_evaluated,
        Some(2),
        "top-level unnegated Exists must count matching witness tuples"
    );

    let metas = vec![
        InvariantMeta {
            rule: merged.rules[0].name.clone(),
            summary: "s".into(),
            docs: "d".into(),
            docs_package: None,
            opaque: false,
        },
        InvariantMeta {
            rule: merged.rules[1].name.clone(),
            summary: "s".into(),
            docs: "d".into(),
            docs_package: None,
            opaque: false,
        },
        InvariantMeta {
            rule: merged.rules[2].name.clone(),
            summary: "s".into(),
            docs: "d".into(),
            docs_package: None,
            opaque: false,
        },
        InvariantMeta {
            rule: merged.rules[3].name.clone(),
            summary: "s".into(),
            docs: "d".into(),
            docs_package: None,
            opaque: false,
        },
    ];
    let verdicts = aggregate_verdicts(&metas, &[v_multi, v_when, v_bare, v_exists]);
    assert!(
        verdicts
            .iter()
            .all(|v| v.status == VerdictStatus::Pass && !v.blocking_no_evidence)
    );
}

fn empty_binder() -> siv_ir::ir::ResolvedBinder {
    siv_ir::ir::ResolvedBinder {
        name: "empty".into(),
        bindings: vec![],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    }
}

#[test]
fn optional_fields_6_case_bivalued_matrix_in_sqlite_matches_z3() {
    let mm = r#"
metamodel M {
  entity T { x?: Int }
  entity C { y: Int }
}
"#;
    let cases = [
        ("for t: T assert has(t.x) and t.x > 0", VerdictStatus::Fail),
        ("for t: T assert has(t.x) and t.x != 0", VerdictStatus::Fail),
        (
            "for t: T assert not (has(t.x) and t.x == 0)",
            VerdictStatus::Pass,
        ),
        ("for t: T forbid has(t.x) and t.x <= 0", VerdictStatus::Pass),
        (
            "for t: T assert forall c: C where (has(t.x) and t.x < c.y)",
            VerdictStatus::Fail,
        ),
        (
            "assert forall t: T where (has(t.x) and t.x > 0)",
            VerdictStatus::Fail,
        ),
    ];

    // Verify identically for BOTH omitted attribute and explicit JSON `null`
    let payloads = [
        concat!(
            "{\"kind\":\"entity\",\"id\":\"t1\",\"type\":\"M.T\",\"attrs\":{},\"source_file\":\"a.py\",\"line\":1}\n",
            "{\"kind\":\"entity\",\"id\":\"c1\",\"type\":\"M.C\",\"attrs\":{\"y\":10},\"source_file\":\"a.py\",\"line\":2}\n",
        ),
        concat!(
            "{\"kind\":\"entity\",\"id\":\"t1\",\"type\":\"M.T\",\"attrs\":{\"x\":null},\"source_file\":\"a.py\",\"line\":1}\n",
            "{\"kind\":\"entity\",\"id\":\"c1\",\"type\":\"M.C\",\"attrs\":{\"y\":10},\"source_file\":\"a.py\",\"line\":2}\n",
        ),
    ];

    for (inv_body, expected_status) in cases {
        let src = format!(
            "{mm}\nrule m.r on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ {inv_body} }}\n}}\n"
        );
        let file = siv_lang::parse_file("case.siv", &src).unwrap();
        let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
        let merged = merge_l0_package(&env, &[file]).unwrap();

        for jsonl in payloads {
            let mut store = FactStore::open_in_memory().unwrap();
            ingest_jsonl(&mut store, Cursor::new(jsonl), "test", "f").unwrap();
            project_binder_to_sqlite(&mut store, &env, &empty_binder()).unwrap();
            let v =
                eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
            assert_eq!(
                v.status, expected_status,
                "SQLite mismatch for `{inv_body}` on payload: {jsonl}"
            );
        }
    }

    // `when has(t.x) assert t.x > 0` AND `assert has(t.x) == false`
    let guarded = format!(
        "{mm}\nrule m.guarded on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{\n    for t: T\n    when has(t.x)\n    assert t.x > 0\n  }}\n}}\nrule m.must_be_absent on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{\n    for t: T\n    assert has(t.x) == false\n  }}\n}}\n"
    );
    let gf = siv_lang::parse_file("g.siv", &guarded).unwrap();
    let genv = siv_lang::typecheck_files(std::slice::from_ref(&gf)).unwrap();
    let gmerged = merge_l0_package(&genv, &[gf]).unwrap();

    for (attrs, expected_guarded, expected_absent) in [
        ("{}", VerdictStatus::Pass, VerdictStatus::Pass),
        ("{\"x\":null}", VerdictStatus::Pass, VerdictStatus::Pass),
        ("{\"x\":5}", VerdictStatus::Pass, VerdictStatus::Fail),
        ("{\"x\":-1}", VerdictStatus::Fail, VerdictStatus::Fail),
    ] {
        let jsonl = format!(
            "{{\"kind\":\"entity\",\"id\":\"t1\",\"type\":\"M.T\",\"attrs\":{attrs},\"source_file\":\"a.py\",\"line\":1}}\n"
        );
        let mut store = FactStore::open_in_memory().unwrap();
        ingest_jsonl(&mut store, Cursor::new(&jsonl), "test", "f").unwrap();
        project_binder_to_sqlite(&mut store, &genv, &empty_binder()).unwrap();
        let v =
            eval_declarative_rule(store.connection(), &gmerged, &gmerged.rules[0], "s").unwrap();
        assert_eq!(
            v.status, expected_guarded,
            "has() mismatch for attrs={attrs}"
        );
        let v_eq =
            eval_declarative_rule(store.connection(), &gmerged, &gmerged.rules[1], "s").unwrap();
        assert_eq!(
            v_eq.status, expected_absent,
            "has() == false mismatch for attrs={attrs}"
        );
    }
}

/// An enum literal is a canonical `CoreLit::Enum` whichever side of `==`/`!=` it is written on, and
/// matches the value however an extractor spelled it (bare, `Enum.Variant`, `Mm.Enum.Variant`).
/// Another metamodel's homonymous variant never matches.
#[test]
fn enum_literals_match_on_either_side_and_in_every_spelling() {
    let mm = r#"
metamodel M { enum Color { Red, Green } entity Item { color: Color } }
metamodel Other { enum Color { Red, Blue } entity Thing { color: Color } }
"#;
    let spellings = ["Red", "Color.Red", "M.Color.Red"];
    // (invariant body, stored color, expected)
    let cases: Vec<(&str, &str, VerdictStatus)> = spellings
        .iter()
        .flat_map(|sp| {
            [
                (
                    "for i: Item assert i.color == Color.Red",
                    *sp,
                    VerdictStatus::Pass,
                ),
                (
                    "for i: Item assert Color.Red == i.color",
                    *sp,
                    VerdictStatus::Pass,
                ),
                (
                    "for i: Item assert i.color != Color.Red",
                    *sp,
                    VerdictStatus::Fail,
                ),
                (
                    "for i: Item assert Color.Red != i.color",
                    *sp,
                    VerdictStatus::Fail,
                ),
            ]
        })
        .chain([
            (
                "for i: Item assert Color.Red == i.color",
                "Green",
                VerdictStatus::Fail,
            ),
            (
                "for i: Item assert Color.Red != i.color",
                "Green",
                VerdictStatus::Pass,
            ),
            // A value spelled with another metamodel's enum is not this metamodel's `Red`.
            (
                "for i: Item assert i.color == Color.Red",
                "Other.Color.Red",
                VerdictStatus::Fail,
            ),
        ])
        .collect();

    for (inv_body, stored, expected) in cases {
        let src = format!(
            "{mm}\nrule m.r on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ {inv_body} }}\n}}\n"
        );
        let file = siv_lang::parse_file("enum_sides.siv", &src).unwrap();
        let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
        let merged = merge_l0_package(&env, &[file]).unwrap();
        let jsonl = format!(
            "{{\"kind\":\"entity\",\"id\":\"i0\",\"type\":\"M.Item\",\"attrs\":{{\"color\":\"{stored}\"}},\"source_file\":\"a.py\",\"line\":1}}\n"
        );
        let mut store = FactStore::open_in_memory().unwrap();
        ingest_jsonl(&mut store, Cursor::new(&jsonl), "test", "f").unwrap();
        project_binder_to_sqlite(&mut store, &env, &empty_binder()).unwrap();
        let v = eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
        assert_eq!(
            v.status, expected,
            "SQL verdict mismatch for `{inv_body}` with color stored as {stored:?}"
        );
    }
}

/// `implies` end to end through the SQL back-end: `cond implies prop` is a guarded implication
/// (vacuously true when `cond` is false), unlike `forall x: T where (P and Q)` where `where` is the
/// whole body. Chains are right-associative.
#[test]
fn implies_evaluates_as_guarded_implication_in_sql() {
    let mm = r#"
metamodel M {
  entity Svc { public: Bool  auth: Bool  replicas: Int }
}
"#;
    // (invariant, [(public, auth, replicas)], expected)
    type Svc = (bool, bool, i64);
    let cases: Vec<(&str, &[Svc], VerdictStatus)> = vec![
        // forall ... where (cond implies prop)
        (
            "assert forall s: Svc where (s.public implies s.auth)",
            &[(false, false, 0)],
            VerdictStatus::Pass,
        ),
        (
            "assert forall s: Svc where (s.public implies s.auth)",
            &[(true, true, 0)],
            VerdictStatus::Pass,
        ),
        (
            "assert forall s: Svc where (s.public implies s.auth)",
            &[(true, false, 0)],
            VerdictStatus::Fail,
        ),
        (
            "assert forall s: Svc where (s.public implies s.auth)",
            &[(false, false, 0), (true, false, 0)],
            VerdictStatus::Fail,
        ),
        // the same property through `for ... assert`
        (
            "for s: Svc assert s.public implies s.auth",
            &[(false, true, 0), (true, true, 0), (false, false, 0)],
            VerdictStatus::Pass,
        ),
        (
            "for s: Svc assert s.public implies s.auth",
            &[(true, false, 0)],
            VerdictStatus::Fail,
        ),
        // `forall ... where (P and Q)` (no implies) treats the whole condition as the body, so a
        // non-public service is a violation: the very misuse `implies` replaces.
        (
            "assert forall s: Svc where (s.public and s.auth)",
            &[(false, false, 0)],
            VerdictStatus::Fail,
        ),
        // right associativity: a implies (b implies c)
        (
            "for s: Svc assert s.public implies s.auth implies s.replicas > 1",
            &[(false, false, 0)],
            VerdictStatus::Pass,
        ),
        (
            "for s: Svc assert s.public implies s.auth implies s.replicas > 1",
            &[(true, false, 0)],
            VerdictStatus::Pass,
        ),
        (
            "for s: Svc assert s.public implies s.auth implies s.replicas > 1",
            &[(true, true, 0)],
            VerdictStatus::Fail,
        ),
        (
            "for s: Svc assert s.public implies s.auth implies s.replicas > 1",
            &[(true, true, 2)],
            VerdictStatus::Pass,
        ),
    ];

    for (inv_body, svcs, expected) in cases {
        let src = format!(
            "{mm}\nrule m.r on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ {inv_body} }}\n}}\n"
        );
        let file = siv_lang::parse_file("implies.siv", &src).unwrap();
        let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
        let merged = merge_l0_package(&env, &[file]).unwrap();

        let jsonl: String = svcs
            .iter()
            .enumerate()
            .map(|(i, (public, auth, replicas))| {
                format!(
                    "{{\"kind\":\"entity\",\"id\":\"s{i}\",\"type\":\"M.Svc\",\"attrs\":{{\"public\":{public},\"auth\":{auth},\"replicas\":{replicas}}},\"source_file\":\"a.py\",\"line\":{}}}\n",
                    i + 1
                )
            })
            .collect();
        let mut store = FactStore::open_in_memory().unwrap();
        ingest_jsonl(&mut store, Cursor::new(&jsonl), "test", "f").unwrap();
        project_binder_to_sqlite(&mut store, &env, &empty_binder()).unwrap();
        let v = eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
        assert_eq!(
            v.status, expected,
            "SQL verdict mismatch for `{inv_body}` on {svcs:?}"
        );
    }
}

#[test]
fn strict_projection_groups_bounded_data_quality_errors_and_scopes_to_affected_rules() {
    let src = r#"
metamodel M {
  enum Lifecycle { Active, Expired }
  entity Item {
    name: String
    timeout_ms: Int
    active: Bool
    status: Lifecycle
    note?: String
  }
}
rule m.check on M {
  summary "s"
  docs "d"
  invariant { for i: Item assert i.status == Lifecycle.Active or i.status == Lifecycle.Expired }
}
"#;
    let file = siv_lang::parse_file("m.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();

    // Bad cases: missing required, null on required, string for Int, float for Int, string for Bool, invalid enum
    let bad_attrs = [
        r#"{"name":"a","active":true,"status":"Active"}"#,
        r#"{"name":"a","timeout_ms":null,"active":true,"status":"Active"}"#,
        r#"{"name":"a","timeout_ms":"3000","active":true,"status":"Active"}"#,
        r#"{"name":"a","timeout_ms":1.5,"active":true,"status":"Active"}"#,
        r#"{"name":"a","timeout_ms":3000,"active":"true","status":"Active"}"#,
        r#"{"name":"a","timeout_ms":3000,"active":true,"status":"Bogus"}"#,
        r#"{"name":"a","timeout_ms":3000,"active":true,"status":"WrongEnum.Active"}"#,
        r#"{"name":"a","timeout_ms":3000,"active":true,"status":"Active","note":123}"#,
    ];

    for attrs in bad_attrs {
        let jsonl = format!(
            "{{\"kind\":\"entity\",\"id\":\"i1\",\"type\":\"M.Item\",\"attrs\":{attrs},\"source_file\":\"a.yaml\",\"line\":1}}\n"
        );
        let mut store = FactStore::open_in_memory().unwrap();
        ingest_jsonl(&mut store, Cursor::new(&jsonl), "ext", "a.yaml").unwrap();
        let proj = project_binder_to_sqlite(&mut store, &env, &empty_binder()).unwrap();
        assert!(
            !proj.data_quality_errors.is_empty(),
            "expected grouped data-quality error for attrs={attrs}"
        );
        // Rule on M gets an ERROR verdict; an unrelated rule on OtherMM is unaffected
        let err_bv = siv_runner::data_quality_verdict_for_rule(
            "m.check",
            &["M".to_string()],
            &proj.data_quality_errors,
        )
        .expect("affected rule on M must receive DataQuality ERROR verdict");
        assert_eq!(err_bv.status, VerdictStatus::Error);
        assert_eq!(
            err_bv.error.as_ref().unwrap().kind,
            siv_ir::verdict::ErrorKind::DataQuality
        );
        assert!(
            siv_runner::data_quality_verdict_for_rule(
                "other.rule",
                &["OtherMM".to_string()],
                &proj.data_quality_errors
            )
            .is_none(),
            "unaffected metamodel rule must not be cancelled"
        );
    }

    // 10 bad entities must be grouped into 1 `(M.Item, timeout_ms)` group with capped examples (MAX_DQ_EXAMPLES = 5)
    let mut bulk = String::new();
    for idx in 0..10 {
        bulk.push_str(&format!(
            "{{\"kind\":\"entity\",\"id\":\"i{idx}\",\"type\":\"M.Item\",\"attrs\":{{\"name\":\"a\",\"timeout_ms\":\"bad\",\"active\":true,\"status\":\"Active\"}},\"source_file\":\"a.yaml\",\"line\":{idx}}}\n"
        ));
    }
    let mut bulk_store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut bulk_store, Cursor::new(&bulk), "ext", "a.yaml").unwrap();
    let bulk_proj = project_binder_to_sqlite(&mut bulk_store, &env, &empty_binder()).unwrap();
    assert_eq!(bulk_proj.data_quality_errors.len(), 1);
    assert_eq!(bulk_proj.data_quality_errors[0].count, 10);
    assert_eq!(
        bulk_proj.data_quality_errors[0].examples.len(),
        siv_runner::MAX_DQ_EXAMPLES
    );
    assert!(bulk_proj.format_data_quality_summary().contains("+5 more"));

    // Valid cases: optional `note` absent or null, and all 3 enum encodings
    for status in ["Active", "Lifecycle.Active", "M.Lifecycle.Active"] {
        let jsonl = format!(
            "{{\"kind\":\"entity\",\"id\":\"i1\",\"type\":\"M.Item\",\"attrs\":{{\"name\":\"a\",\"timeout_ms\":1000,\"active\":true,\"status\":\"{status}\",\"note\":null}},\"source_file\":\"a.yaml\",\"line\":1}}\n"
        );
        let mut store = FactStore::open_in_memory().unwrap();
        ingest_jsonl(&mut store, Cursor::new(&jsonl), "ext", "a.yaml").unwrap();
        let proj = project_binder_to_sqlite(&mut store, &env, &empty_binder())
            .unwrap_or_else(|e| panic!("valid enum '{status}' should project cleanly: {e}"));
        assert!(proj.data_quality_errors.is_empty());
        let v = eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
        assert_eq!(v.status, VerdictStatus::Pass);
    }
}

#[test]
fn binder_filter_string_equality_is_exact_while_enum_matching_resolves_against_type_env() {
    let mm_src = r#"
metamodel StorageAsset {
  enum Lifecycle { Active, Expired }
  entity Obj { status: Lifecycle }
}
"#;
    let mm_file = siv_lang::parse_file("mm.siv", mm_src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&mm_file)).unwrap();

    let parse_filter = |filter_src: &str| {
        let src = format!("binder b {{ bind x.E where {filter_src} as StorageAsset.Obj }}");
        let file = siv_lang::parse_file("b.siv", &src).unwrap();
        let Declaration::Binder(b) = &file.declarations[0] else {
            unreachable!();
        };
        let siv_ir::ast::BinderItem::Bind(bi) = &b.items[0] else {
            unreachable!();
        };
        bi.filter.clone().unwrap()
    };

    let mut host_attrs = BTreeMap::new();
    host_attrs.insert(
        "host".to_string(),
        serde_json::Value::String("db.internal".to_string()),
    );

    // String equality must NOT match merely by last `.`-delimited segment
    let eval =
        |env: &siv_lang::TypeEnv, expr: &Expr, attrs: &BTreeMap<String, serde_json::Value>| {
            siv_runner::eval_attr_filter(env, expr, attrs).unwrap()
        };
    assert!(!eval(
        &env,
        &parse_filter("host == \"api.internal\""),
        &host_attrs
    ));
    assert!(eval(
        &env,
        &parse_filter("host != \"api.internal\""),
        &host_attrs
    ));
    assert!(eval(
        &env,
        &parse_filter("host == \"db.internal\""),
        &host_attrs
    ));
    // Absent attribute under `!=` evaluates to false (bivalued)
    assert!(!eval(
        &env,
        &parse_filter("host != \"api.internal\""),
        &BTreeMap::new()
    ));

    // Unknown uppercase `FakeEnum.Active` is NOT treated as an enum by capitalization heuristic
    let mut fake_attrs = BTreeMap::new();
    fake_attrs.insert(
        "status".to_string(),
        serde_json::Value::String("Active".to_string()),
    );
    assert!(!eval(
        &env,
        &parse_filter("status == FakeEnum.Active"),
        &fake_attrs
    ));

    // Real enum resolved via TypeEnv matches unqualified and exact-qualifier strings only
    let enum_filter = parse_filter("status == Lifecycle.Active");
    for (raw, expected) in [
        ("Active", true),
        ("Lifecycle.Active", true),
        ("StorageAsset.Lifecycle.Active", true),
        ("OtherEnum.Active", false),
        ("Expired", false),
    ] {
        let mut attrs = BTreeMap::new();
        attrs.insert(
            "status".to_string(),
            serde_json::Value::String(raw.to_string()),
        );
        assert_eq!(
            eval(&env, &enum_filter, &attrs),
            expected,
            "enum filter mismatch for raw='{raw}'"
        );
    }
}

#[test]
fn projection_rejects_cross_extractor_entity_id_collision() {
    let src = r#"
metamodel M {
  entity Node { name: String }
}
"#;
    let file = siv_lang::parse_file("m.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();

    let mut store = FactStore::open_in_memory().unwrap();
    let f1 = r#"{"kind":"entity","id":"users","type":"M.Node","attrs":{"name":"users_tbl"},"source_file":"a.sql","line":1}"#;
    let f2 = r#"{"kind":"entity","id":"users","type":"M.Node","attrs":{"name":"users_svc"},"source_file":"a.yaml","line":1}"#;
    ingest_jsonl(&mut store, Cursor::new(f1), "sql-ext", "a.sql").unwrap();
    ingest_jsonl(&mut store, Cursor::new(f2), "k8s-ext", "a.yaml").unwrap();

    let err = project_binder_to_sqlite(&mut store, &env, &empty_binder())
        .expect_err("same entity ID emitted by two different extractors must fail");
    assert!(
        matches!(err, siv_runner::RunnerError::EntityIdCollision(_)),
        "expected EntityIdCollision, got {err:?}"
    );
}

#[test]
fn relation_only_dangling_endpoint_creates_no_ghost_member_and_is_diagnosed() {
    let src = r#"
metamodel Net {
  entity Worker { timeout_ms: Int }
  entity Gateway { timeout_ms: Int }
  relation Gateway.fronts(Worker)
}
rule net.worker_pos on Net {
  summary "Worker timeout must be positive"
  docs "d1.md"
  invariant { for w: Worker assert w.timeout_ms > 0 }
}
rule net.chain on Net {
  summary "Gateway timeout must exceed worker timeout"
  docs "d2.md"
  invariant {
    for w: Worker, g: Gateway
    when g.fronts(w)
    assert w.timeout_ms < g.timeout_ms
  }
}
"#;
    let file = siv_lang::parse_file("net.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let binder = siv_ir::ir::ResolvedBinder {
        name: "b".into(),
        bindings: vec![],
        relation_bindings: vec![siv_ir::ir::ResolvedRelationBinding {
            source_relation: "k8s.Service.fronts".into(),
            targets: vec!["Net.Gateway.fronts".into()],
            defined_in: siv_ir::Span::default(),
        }],
        unclassified_policies: vec![],
    };

    let jsonl = concat!(
        "{\"kind\":\"entity\",\"id\":\"gw1\",\"type\":\"Net.Gateway\",\"attrs\":{\"timeout_ms\":3000},\"source_file\":\"gw.yaml\",\"line\":1}\n",
        "{\"kind\":\"relation\",\"name\":\"k8s.Service.fronts\",\"from\":\"gw1\",\"to\":\"ghost-worker\",\"source_file\":\"gw.yaml\",\"line\":4}\n",
    );
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(jsonl), "k8s", "gw.yaml").unwrap();
    let err = project_binder_to_sqlite(&mut store, &env, &binder)
        .unwrap_err()
        .to_string();
    for part in [
        "k8s.Service.fronts: 1 missing",
        "gw.yaml:4",
        "to 'ghost-worker'",
        "Net.Worker",
    ] {
        assert!(err.contains(part), "{err}");
    }

    let ghost_rows: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM mm_members WHERE entity_id = 'ghost-worker'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        ghost_rows, 0,
        "dangling endpoint must not create a ghost mm_members row"
    );

    let rows: i64 = store
        .connection()
        .query_row("SELECT COUNT(*) FROM mm_members", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0, "failing projection rolls back valid members too");

    // Resolution runs after assembly. A different extractor can supply the
    // target in another file, even when the edge was ingested first.
    let worker = r#"{"kind":"entity","id":"ghost-worker","type":"Net.Worker","attrs":{"timeout_ms":500},"source_file":"worker.toml","line":2}"#;
    ingest_jsonl(&mut store, Cursor::new(worker), "service", "worker.toml").unwrap();
    let projection = project_binder_to_sqlite(&mut store, &env, &binder).unwrap();
    assert_eq!(projection.projected_relations, 1);
    assert_eq!(projection.projected_entities, 2);

    // A retry after a failed projection and a subsequent complete rebuild
    // must both publish the same relation through both covering indexes.
    for pass in 0..2 {
        if pass == 1 {
            project_binder_to_sqlite(&mut store, &env, &binder).unwrap();
        }
        for index in ["idx_mm_rels_lookup", "idx_mm_rels_rev"] {
            let count: i64 = store.connection().query_row(
                &format!("SELECT COUNT(*) FROM mm_rels INDEXED BY {index}
                WHERE canonical_rel='Net.Gateway.fronts' AND from_id='gw1' AND to_id='ghost-worker'"),
                [],
                |row| row.get(0),
            ).unwrap();
            assert_eq!(count, 1, "{index} after rebuild {pass}");
        }
    }
}

#[test]
fn filters_constrain_relation_types_without_changing_membership() {
    let file = siv_lang::parse_file(
        "m.siv",
        r#"
metamodel M {
  entity Function { visible: Bool }
  subset PublicFunction of Function
  relation Function.calls(Function)
  relation PublicFunction.calls_public(PublicFunction)
}
"#,
    )
    .unwrap();
    let env = siv_lang::typecheck_files(&[file]).unwrap();
    let config = r#"binder b {
       bind all_functions: raw.F as M.Function
       bind public_f: raw.F where visible == true as M.PublicFunction
       bind relation raw.F.calls as M.Function.calls
    }"#;
    let facts = [
        entity_line("public", "raw.F", serde_json::json!({"visible":true})),
        entity_line("private", "raw.F", serde_json::json!({"visible":false})),
        r#"{"kind":"relation","name":"raw.F.calls","from":"public","to":"private","source_file":"f","line":8}"#.to_owned()
    ];
    let (store, projection) = project_with(&env, config, &facts);
    assert_eq!(projection.projected_relations, 1);
    let members: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM mm_members WHERE canonical_type='M.PublicFunction'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(members, 1);
    let narrow = config.replace("M.Function.calls", "M.PublicFunction.calls_public");
    let err = projection_error(&env, &narrow, &facts);
    for part in [
        "raw.F.calls: 1 wrong type",
        "f:8",
        "to 'private'",
        "expected M.PublicFunction",
        "found M.Function",
    ] {
        assert!(err.contains(part), "{err}");
    }
}

#[test]
fn membership_index_distinguishes_absent_unbound_and_overlapping_endpoints() {
    let file = siv_lang::parse_file(
        "m.siv",
        "metamodel M { entity Root {} subset Z of Root subset A of Root subset B of Root relation Root.calls(B) }",
    )
    .unwrap();
    let env = siv_lang::typecheck_files(&[file]).unwrap();
    let mut facts = vec![
        entity_line("from", "M.Root", serde_json::json!({})),
        entity_line("other", "raw.Other", serde_json::json!({})),
        entity_line("both", "raw.Both", serde_json::json!({})),
        r#"{"kind":"relation","name":"M.Root.calls","from":"from","to":["both","other","gone"]}"#
            .to_owned(),
    ];
    let config = "binder b { bind both: raw.Both as M.Z, M.A }";
    let err = projection_error(&env, config, &facts);
    for part in [
        "M.Root.calls: 1 missing",
        "M.Root.calls: 2 wrong type",
        "to 'other' expected M.B for M.Root.calls, found no membership",
        "to 'both' expected M.B for M.Root.calls, found M.A, M.Root, M.Z",
    ] {
        assert!(err.contains(part), "{err}");
    }
    facts.reverse();
    let reversed = config.replace("M.Z, M.A", "M.A, M.Z");
    assert_eq!(err, projection_error(&env, &reversed, &facts));
}

#[test]
fn empty_and_missing_endpoints_are_grouped_with_bounded_examples() {
    let file =
        siv_lang::parse_file("m.siv", "metamodel M { entity T {} relation T.calls(T) }").unwrap();
    let env = siv_lang::typecheck_files(&[file]).unwrap();
    let mut facts = vec![
        entity_line("x", "M.T", serde_json::json!({})),
        r#"{"kind":"relation","name":"M.T.calls","from":"x","to":[]}"#.to_owned(),
        r#"{"kind":"relation","name":"M.T.calls","from":"x","to":["x","absent-8"]}"#.to_owned(),
        r#"{"kind":"relation","name":"unused.raw","from":"x","to":"missing"}"#.to_owned(),
    ];
    for i in 0..8 {
        facts.push(serde_json::json!({"kind":"relation","name":"M.T.calls","from":"x","to":format!("absent-{i}")}).to_string());
    }
    let err = projection_error(&env, "binder b {}", &facts);
    for part in [
        "M.T.calls: 1 empty target list",
        "M.T.calls: 9 missing",
        "unused.raw: 1 missing",
    ] {
        assert!(err.contains(part), "{err}");
    }
    assert_eq!(err.matches("absent-").count(), siv_runner::MAX_DQ_EXAMPLES);
    facts.reverse();
    assert_eq!(err, projection_error(&env, "binder b {}", &facts));
}

#[test]
fn bind_relation_does_not_resurrect_override_excluded_entity() {
    let src = r#"
metamodel M {
  entity Base { name: String }
  subset Sub1 of Base
  subset Sub2 of Base
  entity Other { name: String }
  relation Base.links_base(Other)
  relation Sub1.links_sub1(Other)
  relation Sub2.links_sub2(Other)
}
rule m.no_sub1 on M {
  summary "Excluded Sub1 entity must not appear"
  docs "d1.md"
  invariant { for s: Sub1 assert s.name == "allowed" }
}
"#;
    let file = siv_lang::parse_file("m.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();

    let binder_src = r#"
binder b {
  bind b1: raw.Item as M.Sub1
  override b.b1 {
    exclude where name in ["excl_only", "excl_sub1_only"]
    because "excluded by override"
  }
  bind b2: raw.Item where name in ["excl_sub1_only"] as M.Sub2
  bind b3: raw.Other as M.Other
  bind relation raw.rel_base as M.Base.links_base
  bind relation raw.rel_sub1 as M.Sub1.links_sub1
  bind relation raw.rel_sub2 as M.Sub2.links_sub2
}
"#;
    let facts = vec![
        entity_line("e_excl", "raw.Item", serde_json::json!({"name": "excl_only"})),
        entity_line("e_split", "raw.Item", serde_json::json!({"name": "excl_sub1_only"})),
        entity_line("e_ok", "raw.Item", serde_json::json!({"name": "allowed"})),
        entity_line("e_other", "raw.Other", serde_json::json!({"name": "o1"})),
        serde_json::json!({"kind":"relation","name":"raw.rel_base","from":"e_excl","to":"e_other","source_file":"f.json","line":10}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.rel_sub1","from":"e_excl","to":"e_other","source_file":"f.json","line":11}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.rel_sub1","from":"e_split","to":"e_other","source_file":"f.json","line":12}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.rel_sub2","from":"e_split","to":"e_other","source_file":"f.json","line":13}).to_string(),
    ];

    let err = projection_error(&env, binder_src, &facts);
    for part in [
        "raw.rel_base: 1 excluded",
        "raw.rel_sub1: 2 excluded",
        "e_excl",
        "e_split",
    ] {
        assert!(err.contains(part), "{err}");
    }
    let valid: Vec<_> = facts
        .into_iter()
        .filter(|s| !s.contains("raw.rel_base") && !s.contains("raw.rel_sub1"))
        .collect();
    let (store, proj) = project_with(&env, binder_src, &valid);
    assert_eq!(proj.projected_relations, 1);

    let members_of = |ty: &str| -> Vec<String> {
        store
            .connection()
            .prepare("SELECT entity_id FROM mm_members WHERE canonical_type = ?1 ORDER BY 1")
            .unwrap()
            .query_map([ty], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };

    // `e_excl` was excluded from Sub1 and bound nowhere else: neither Sub1 nor Base may resurrect it.
    assert_eq!(members_of("M.Sub1"), vec!["e_ok"]);
    // `e_split` was excluded from Sub1 by b1, legitimately bound to Sub2 by b2: keeps Sub2 + Base, not Sub1.
    assert_eq!(members_of("M.Sub2"), vec!["e_split"]);
    assert_eq!(members_of("M.Base"), vec!["e_ok", "e_split"]);

    let v = eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
    assert_eq!(v.status, VerdictStatus::Pass);
    assert!(v.findings.is_empty());
}

#[test]
fn excluded_and_dangling_endpoints_do_not_form_paths_or_cycles_and_match_backend_input() {
    use siv_runner::{RuleSubject, build_least_privilege_input};

    let src = r#"
metamodel G {
  entity Base {
    name: String
    role: String
  }
  subset Sub1 of Base
  subset Sub2 of Base
  relation Base.calls(Base)
  relation Sub1.sub1_calls(Sub1)
  relation Sub2.sub2_calls(Sub2)
}
opaque rule g.inspect on G { summary "s" reason "r" docs "d" }
rule g.no_base_reach on G {
  summary "start must not reach sink over Base.calls"
  docs "d1.md"
  invariant {
    for a: Base, c: Base
    when a.role == "start" and c.role == "sink"
    forbid a.reaches(c, via: calls)
  }
}
rule g.acyclic_base on G {
  summary "Base.calls must be acyclic"
  docs "d2.md"
  invariant {
    assert acyclic(calls)
  }
}
rule g.no_sub1_reach on G {
  summary "Sub1 must not reach sink over Sub1.sub1_calls"
  docs "d3.md"
  invariant {
    for a: Sub1, c: Sub1
    when a.role == "start" and c.role == "sink"
    forbid a.reaches(c, via: sub1_calls)
  }
}
"#;
    let file = siv_lang::parse_file("g.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    let r_base_reach = merged
        .rules
        .iter()
        .find(|r| r.name == "g.no_base_reach")
        .unwrap();
    let r_sub1_reach = merged
        .rules
        .iter()
        .find(|r| r.name == "g.no_sub1_reach")
        .unwrap();

    // Helper: independent reachability evaluator over the projected `BackendInput` (simulating a
    // custom Back-end) so we verify 100% parity between declarative SQL and custom Back-ends.
    let backend_start_reaches_sink = |inp: &siv_ir::backend::BackendInput,
                                      rel_name: &str|
     -> bool {
        let mut adj: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
        for r in &inp.relations {
            if r.name == rel_name {
                adj.entry(r.from.as_str()).or_default().push(r.to.as_str());
            }
        }
        let starts: Vec<&str> = inp
            .entities
            .iter()
            .filter(|e| e.attrs.get("role").and_then(|v| v.as_str()) == Some("start"))
            .map(|e| e.id.as_str())
            .collect();
        let sinks: std::collections::HashSet<&str> = inp
            .entities
            .iter()
            .filter(|e| e.attrs.get("role").and_then(|v| v.as_str()) == Some("sink"))
            .map(|e| e.id.as_str())
            .collect();
        for s in starts {
            let mut seen = std::collections::HashSet::new();
            let mut stack = vec![s];
            while let Some(u) = stack.pop() {
                if let Some(nexts) = adj.get(u) {
                    for &v in nexts {
                        if sinks.contains(v) {
                            return true;
                        }
                        if seen.insert(v) {
                            stack.push(v);
                        }
                    }
                }
            }
        }
        false
    };

    let binder_src = r#"
binder b {
  bind b1: raw.Node as G.Sub1
  override b.b1 {
    exclude where name in ["B_excl", "B_split"]
    because "excluded from Sub1"
  }
  bind b2: raw.Node where name in ["B_split"] as G.Sub2
  bind relation raw.calls as G.Base.calls
  bind relation raw.sub1_calls as G.Sub1.sub1_calls
  bind relation raw.sub2_calls as G.Sub2.sub2_calls
}
"#;

    // A filtered bridge must abort projection before reaches can report a false pass.
    let facts_path = vec![
        entity_line("A", "raw.Node", serde_json::json!({"name": "A", "role": "start"})),
        entity_line("B_excl", "raw.Node", serde_json::json!({"name": "B_excl", "role": "mid"})),
        entity_line("C", "raw.Node", serde_json::json!({"name": "C", "role": "sink"})),
        serde_json::json!({"kind":"relation","name":"raw.calls","from":"A","to":"B_excl","source_file":"f","line":4}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.calls","from":"B_excl","to":"C","source_file":"f","line":5}).to_string(),
    ];
    let err = projection_error(&env, binder_src, &facts_path);
    for text in ["raw.calls: 2 excluded", "from 'B_excl'", "to 'B_excl'"] {
        assert!(err.contains(text), "{err}");
    }

    let facts_cycle = vec![
        entity_line("A", "raw.Node", serde_json::json!({"name": "A", "role": "start"})),
        entity_line("B_excl", "raw.Node", serde_json::json!({"name": "B_excl", "role": "mid"})),
        serde_json::json!({"kind":"relation","name":"raw.calls","from":"A","to":"B_excl","source_file":"f","line":4}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.calls","from":"B_excl","to":"A","source_file":"f","line":5}).to_string(),
    ];
    let err = projection_error(&env, binder_src, &facts_cycle);
    assert!(err.contains("raw.calls: 2 excluded"), "{err}");

    let facts_dangling = vec![
        entity_line("A", "raw.Node", serde_json::json!({"name": "A", "role": "start"})),
        entity_line("C", "raw.Node", serde_json::json!({"name": "C", "role": "sink"})),
        serde_json::json!({"kind":"relation","name":"raw.calls","from":"A","to":"ghost","source_file":"f","line":4}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.calls","from":"ghost","to":"C","source_file":"f","line":5}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.calls","from":"ghost","to":"A","source_file":"f","line":6}).to_string(),
    ];
    let err = projection_error(&env, binder_src, &facts_dangling);
    assert!(err.contains("raw.calls: 3 missing"), "{err}");

    // B_split remains a valid Base through its sibling Sub2 membership.
    let facts_split = vec![
        entity_line("A", "raw.Node", serde_json::json!({"name": "A", "role": "start"})),
        entity_line("B_split", "raw.Node", serde_json::json!({"name": "B_split", "role": "mid"})),
        entity_line("C", "raw.Node", serde_json::json!({"name": "C", "role": "sink"})),
        serde_json::json!({"kind":"relation","name":"raw.calls","from":"A","to":"B_split","source_file":"f","line":4}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.calls","from":"B_split","to":"C","source_file":"f","line":5}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.sub1_calls","from":"A","to":"B_split","source_file":"f","line":6}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.sub1_calls","from":"B_split","to":"C","source_file":"f","line":7}).to_string(),
    ];
    let err = projection_error(&env, binder_src, &facts_split);
    assert!(err.contains("raw.sub1_calls: 2 excluded"), "{err}");
    let (store, proj) = project_with(&env, binder_src, &facts_split[..5]);
    assert_eq!(proj.projected_relations, 2);

    let v_base = eval_declarative_rule(store.connection(), &merged, r_base_reach, "s").unwrap();
    let subject = RuleSubject::opaque(&env, "g.inspect").unwrap();
    let input = build_least_privilege_input(store.connection(), subject).unwrap();
    assert_eq!(v_base.status, VerdictStatus::Fail);
    assert_eq!(v_base.entities_evaluated, Some(1), "pair (A, C) evaluated");
    assert_eq!(
        input.entities.len(),
        3,
        "A, B_split, and C are Base members"
    );
    assert!(
        input
            .entities
            .iter()
            .all(|e| e.types.iter().any(|ty| ty == "G.Base"))
    );
    assert_eq!(input.relations.len(), 2);
    assert!(backend_start_reaches_sink(&input, "G.Base.calls"));

    let v_sub1 = eval_declarative_rule(store.connection(), &merged, r_sub1_reach, "s").unwrap();
    assert_eq!(v_sub1.status, VerdictStatus::Pass);
    assert_eq!(v_sub1.entities_evaluated, Some(1), "pair (A, C) evaluated");
    // The opaque input contains all of G, including both sibling subsets.
    let sub1: Vec<_> = input
        .entities
        .iter()
        .filter(|e| e.types.iter().any(|ty| ty == "G.Sub1"))
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(sub1, ["A", "C"]);
    assert!(
        !input
            .relations
            .iter()
            .any(|r| r.name == "G.Sub1.sub1_calls")
    );
    assert!(!backend_start_reaches_sink(&input, "G.Sub1.sub1_calls"));
}

#[test]
fn relation_closure_is_per_edge_and_matches_smt_typed_implication_contract() {
    let src = r#"
metamodel M1 {
  entity Base { name: String }
  subset Sub1 of Base
  subset Sub2 of Base
  relation Sub1.r1(Sub1)
  relation Base.r2(Base)
}
metamodel M2 {
  entity Peer { name: String }
  relation Peer.links(Peer)
}
rule m1.r2_check on M1 {
  summary "placeholder"
  docs "d.md"
  invariant { for x: Base assert x.name != "" }
}
rule m2.links_check on M2 {
  summary "placeholder"
  docs "d.md"
  invariant { for p: Peer assert p.name != "" }
}
"#;
    let file = siv_lang::parse_file("m.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();

    let binder_src = r#"
binder b {
  bind b1: raw.Node as M1.Sub1
  override b.b1 {
    exclude where name in ["split", "excl"]
    because "excluded from Sub1"
  }
  bind b2: raw.Node where name in ["split"] as M1.Sub2
  bind relation raw.edge as M1.Sub1.r1
  bind relation M1.Sub1.r1 as M1.Base.r2
  bind relation M1.Sub1.r1 as M2.Peer.links
}
"#;

    // An invalid entry in a multi-target fact invalidates the whole projection.
    let facts = vec![
        entity_line("a", "raw.Node", serde_json::json!({"name": "a"})),
        entity_line("ok", "raw.Node", serde_json::json!({"name": "ok"})),
        entity_line("split", "raw.Node", serde_json::json!({"name": "split"})),
        entity_line("excl", "raw.Node", serde_json::json!({"name": "excl"})),
        entity_line("other_u", "raw.Other", serde_json::json!({"name": "other_u"})),
        serde_json::json!({"kind":"relation","name":"raw.edge","from":"a","to":["ok","split"],"source_file":"f","line":10}).to_string(),
        serde_json::json!({"kind":"relation","name":"M1.Sub1.r1","from":"a","to":"excl","source_file":"f","line":11}).to_string(),
        serde_json::json!({"kind":"relation","name":"raw.edge","from":"other_u","to":"excl","source_file":"f","line":12}).to_string(),
    ];

    let err = projection_error(&env, binder_src, &facts);
    for part in ["from 'other_u'", "to 'split'", "to 'excl'", "M2.Peer"] {
        assert!(err.contains(part), "{err}");
    }
    let mut valid = facts[..5].to_vec();
    valid.push(
        serde_json::json!({"kind":"relation","name":"raw.edge","from":"a","to":"ok"}).to_string(),
    );
    // Even an otherwise valid edge needs independent membership for each
    // transitive destination. Cycles and diamonds must not duplicate edges.
    let err = projection_error(&env, binder_src, &valid);
    assert!(err.contains("M2.Peer for M2.Peer.links"), "{err}");
    let explicit = binder_src.replace("bind b1: raw.Node as M1.Sub1", "bind b1: raw.Node as M1.Sub1, M2.Peer")
        .replace("bind relation raw.edge as M1.Sub1.r1",
            "bind relation raw.edge as M1.Sub1.r1, M1.Base.r2\n  bind relation M1.Base.r2 as M1.Sub1.r1");
    let (store, proj) = project_with(&env, &explicit, &valid);

    let edges_of = |rel: &str| -> Vec<(String, String)> {
        store
            .connection()
            .prepare("SELECT from_id, to_id FROM mm_rels WHERE canonical_rel = ?1 ORDER BY 1, 2")
            .unwrap()
            .query_map([rel], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    let members_of = |ty: &str| -> Vec<String> {
        store
            .connection()
            .prepare("SELECT entity_id FROM mm_members WHERE canonical_type = ?1 ORDER BY 1")
            .unwrap()
            .query_map([ty], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };

    assert_eq!(edges_of("M1.Sub1.r1"), vec![("a".into(), "ok".into())]);
    assert_eq!(edges_of("M1.Base.r2"), vec![("a".into(), "ok".into())]);
    assert_eq!(edges_of("M2.Peer.links"), vec![("a".into(), "ok".into())]);
    assert_eq!(proj.projected_relations, 3);

    // The relation does not change any membership.
    assert_eq!(members_of("M1.Sub1"), vec!["a", "ok"]);
    assert_eq!(members_of("M1.Base"), vec!["a", "ok", "split"]);
    assert_eq!(members_of("M2.Peer"), vec!["a", "ok"]);

    let v_m1 = eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
    let v_m2 = eval_declarative_rule(store.connection(), &merged, &merged.rules[1], "s").unwrap();
    assert_eq!(v_m1.entities_evaluated, Some(3));
    assert_eq!(v_m2.entities_evaluated, Some(2));
}

#[test]
fn unbound_raw_relations_are_counted_per_name_and_near_misses_get_a_suggestion() {
    // `bind relation toy.W.has_c` is a raw source with no metamodel declaration, so the
    // extractor's short spelling `W.has_c` reaches neither it nor any declared relation.
    let file = siv_lang::parse_file(
        "m.siv",
        "metamodel M {\n  entity W {}\n  entity C {}\n  relation W.has_cc(C)\n}\n",
    )
    .unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let mut binder = empty_binder();
    binder
        .relation_bindings
        .push(siv_ir::ir::ResolvedRelationBinding {
            source_relation: "toy.W.has_c".into(),
            targets: vec!["M.W.has_cc".into()],
            defined_in: Default::default(),
        });
    let input = concat!(
        "{\"kind\":\"entity\",\"id\":\"w\",\"type\":\"M.W\"}\n",
        "{\"kind\":\"entity\",\"id\":\"c\",\"type\":\"M.C\"}\n",
        "{\"kind\":\"relation\",\"name\":\"W.has_c\",\"from\":\"w\",\"to\":\"c\",\"source_file\":\"a.txt\",\"line\":3}\n",
        "{\"kind\":\"relation\",\"name\":\"W.has_c\",\"from\":\"w\",\"to\":\"c\",\"source_file\":\"a.txt\",\"line\":4}\n",
        "{\"kind\":\"relation\",\"name\":\"toy.W.has_c\",\"from\":\"w\",\"to\":\"c\",\"source_file\":\"a.txt\",\"line\":5}\n",
        "{\"kind\":\"relation\",\"name\":\"toy.W.other\",\"from\":\"w\",\"to\":\"c\",\"source_file\":\"a.txt\",\"line\":6}\n",
    );
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(input), "toy", "a.txt").unwrap();
    let proj = project_binder_to_sqlite(&mut store, &env, &binder).unwrap();

    // The correctly spelled fact binds; the two short ones and the unrelated one are dropped.
    assert_eq!(proj.projected_relations, 1);
    let names: Vec<(&str, usize, Option<&str>)> = proj
        .unbound_relations
        .iter()
        .map(|u| (u.relation.as_str(), u.facts, u.suggestion.as_deref()))
        .collect();
    assert_eq!(
        names,
        vec![
            ("W.has_c", 2, Some("toy.W.has_c")),
            ("toy.W.other", 1, None),
        ]
    );
    assert_eq!(proj.unbound_relations[0].source_file, "a.txt");
    assert_eq!(proj.unbound_relations[0].line, 3);
}

#[test]
fn relations_that_resolve_to_a_declared_relation_or_a_binding_are_not_unbound() {
    let file = siv_lang::parse_file(
        "m.siv",
        "metamodel M {\n  entity W {}\n  entity C {}\n  relation W.has_c(C)\n}\n",
    )
    .unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let mut binder = empty_binder();
    binder
        .relation_bindings
        .push(siv_ir::ir::ResolvedRelationBinding {
            source_relation: "toy.W.runs".into(),
            targets: vec!["M.W.has_c".into()],
            defined_in: Default::default(),
        });
    let mut input = String::from(
        "{\"kind\":\"entity\",\"id\":\"w\",\"type\":\"M.W\"}\n{\"kind\":\"entity\",\"id\":\"c\",\"type\":\"M.C\"}\n",
    );
    for name in ["M.W.has_c", "W.has_c", "toy.W.runs"] {
        input.push_str(&format!(
            "{{\"kind\":\"relation\",\"name\":\"{name}\",\"from\":\"w\",\"to\":\"c\"}}\n"
        ));
    }
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(input), "toy", "a.txt").unwrap();
    let proj = project_binder_to_sqlite(&mut store, &env, &binder).unwrap();
    assert_eq!(proj.unbound_relations, vec![]);
    assert_eq!(proj.projected_relations, 3);
}

#[test]
fn data_quality_error_is_blocking_even_without_a_count() {
    let src = r#"
metamodel Net {
  entity Worker { timeout_ms: Int }
}
rule net.worker_pos on Net {
  summary "Worker timeout must be positive"
  docs "d1.md"
  invariant { for w: Worker assert w.timeout_ms > 0 }
}
"#;
    let file = siv_lang::parse_file("net.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();

    // Missing required `timeout_ms` triggers a DataQuality group on `Net.Worker`
    let jsonl = r#"{"kind":"entity","id":"w1","type":"Net.Worker","attrs":{},"source_file":"w.yaml","line":1}"#;
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(jsonl), "k8s", "w.yaml").unwrap();
    let proj = project_binder_to_sqlite(&mut store, &env, &empty_binder()).unwrap();
    assert_eq!(proj.data_quality_errors.len(), 1);

    let dq_verdict = siv_runner::data_quality_verdict_for_rule(
        &merged.rules[0].name,
        &merged.rules[0].metamodels,
        &proj.data_quality_errors,
    )
    .expect("rule on Net must receive synthetic DataQuality ERROR verdict");
    assert_eq!(dq_verdict.entities_evaluated, None);
    assert_eq!(dq_verdict.status, VerdictStatus::Error);

    let metas = vec![InvariantMeta {
        rule: merged.rules[0].name.clone(),
        summary: "s".into(),
        docs: "d1.md".into(),
        docs_package: None,
        opaque: false,
    }];
    let consolidated = aggregate_verdicts(&metas, &[dq_verdict]);
    assert_eq!(consolidated[0].status, VerdictStatus::Error);
    let (_report, exit) = build_guarantee_report("demo".into(), consolidated, vec![], vec![]);
    assert_eq!(exit, ExitCode::Error);
}

// ---------------------------------------------------------------------------
// ADR-005 Amendment 1: mandatory closing `done` record for WASM and formal Back-ends.
// ---------------------------------------------------------------------------
mod backend_stdout_protocol {
    use siv_ir::backend::{BACKEND_SCHEMA_VERSION, BackendInput};
    use siv_ir::manifest::BackendManifest;
    use siv_ir::verdict::{BackendVerdict, ErrorKind, L2Tier, VerdictStatus};
    use siv_runner::{run_formal_backend, run_wasm_backend};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const FINDING: &str =
        r#"{"kind":"finding","entity_id":"e:1","message":"bad","source_file":"a.py","line":3}"#;
    const UNTAGGED_FINDING: &str = r#"{"entity_id":"e:2","message":"bad too"}"#;
    const DONE_PASS: &str = r#"{"kind":"done","status":"pass"}"#;
    const DONE_FAIL: &str = r#"{"kind":"done","status":"fail"}"#;

    fn empty_input() -> BackendInput {
        BackendInput {
            schema_version: BACKEND_SCHEMA_VERSION,
            rule: "t.rule".into(),
            params: BTreeMap::new(),
            entities: vec![],
            relations: vec![],
        }
    }

    fn manifest(execution: serde_json::Value) -> BackendManifest {
        let mut v = serde_json::json!({
            "id": "proto-test",
            "rule": "t.rule",
            "regime": "exact_static",
            "timeout_ms": 5000,
        });
        v.as_object_mut()
            .unwrap()
            .extend(execution.as_object().unwrap().clone());
        serde_json::from_value(v).expect("valid backend manifest")
    }

    fn temp_dir() -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "siv_stdout_proto_{}_{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// WAT module whose `_start` writes exactly `stdout` to fd 1 and exits 0.
    fn wat_emitting(stdout: &str) -> String {
        let data: String = stdout.bytes().map(|b| format!("\\{b:02x}")).collect();
        let len: String = (stdout.len() as u32)
            .to_le_bytes()
            .iter()
            .map(|b| format!("\\{b:02x}"))
            .collect();
        format!(
            r#"(module
  (import "wasi_snapshot_preview1" "fd_write"
    (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 64) "\80\00\00\00{len}")
  (data (i32.const 128) "{data}")
  (func (export "_start")
    (drop (call $fd_write (i32.const 1) (i32.const 64) (i32.const 1) (i32.const 96)))
  )
)
"#
        )
    }

    fn run_wasm(stdout: &str) -> BackendVerdict {
        let dir = temp_dir();
        std::fs::write(dir.join("b.wat"), wat_emitting(stdout)).unwrap();
        let m = manifest(serde_json::json!({"kind": "programmatic", "entry": "b.wat"}));
        let v = run_wasm_backend(&dir, &m, &empty_input(), L2Tier::Empirical);
        let _ = std::fs::remove_dir_all(&dir);
        v
    }

    /// Formal subprocess printing exactly `stdout` (passed as `$0`, so no shell quoting) and exiting 0.
    fn run_formal(stdout: &str) -> BackendVerdict {
        let m = manifest(serde_json::json!({
            "kind": "formal",
            "command": ["sh", "-c", r#"printf '%s' "$0""#, stdout],
        }));
        run_formal_backend(Path::new("."), &m, &empty_input(), L2Tier::Differential)
    }

    fn lines(parts: &[&str]) -> String {
        parts.iter().map(|p| format!("{p}\n")).collect()
    }

    fn assert_invalid(v: &BackendVerdict, needle: &str, label: &str) {
        assert_eq!(v.status, VerdictStatus::Error, "{label}: {v:#?}");
        let err = v.error.as_ref().expect("error detail");
        assert_eq!(err.kind, ErrorKind::InvalidOutput, "{label}: {err:#?}");
        assert!(
            err.stderr_excerpt.contains(needle),
            "{label}: expected message to contain {needle:?}, got {:?}",
            err.stderr_excerpt
        );
        assert!(v.findings.is_empty(), "{label}: error verdict has findings");
    }

    /// Every case runs through BOTH the WASM and the formal runner (shared parser).
    fn both(stdout: &str) -> [(&'static str, BackendVerdict); 2] {
        [("wasm", run_wasm(stdout)), ("formal", run_formal(stdout))]
    }

    #[test]
    fn empty_stdout_exit_zero_is_invalid_output_not_pass() {
        for stdout in ["", "\n", "  \n\n"] {
            for (label, v) in both(stdout) {
                assert_invalid(&v, "missing closing record", label);
                assert!(v.error.as_ref().unwrap().stderr_excerpt.contains("empty"));
            }
        }
    }

    #[test]
    fn findings_without_done_are_invalid_output() {
        for (label, v) in both(&lines(&[FINDING])) {
            assert_invalid(&v, "missing closing record", label);
            assert!(
                v.error
                    .as_ref()
                    .unwrap()
                    .stderr_excerpt
                    .contains("1 finding record(s)"),
                "{label}"
            );
        }
    }

    #[test]
    fn truncated_stdout_is_invalid_output() {
        // Cut mid-line: not valid JSON, and no `done` either.
        let cut_finding = format!("{}\n{{\"kind\":\"fin", FINDING);
        for (label, v) in both(&cut_finding) {
            assert_invalid(&v, "invalid JSONL at stdout line 2", label);
        }
        let truncated_done = lines(&[FINDING, r#"{"kind":"done","status":"#]);
        for (label, v) in both(&truncated_done) {
            assert_invalid(&v, "invalid JSONL at stdout line 2", label);
        }
    }

    #[test]
    fn done_pass_with_no_findings_is_pass() {
        for (label, v) in both(&lines(&[DONE_PASS])) {
            assert_eq!(v.status, VerdictStatus::Pass, "{label}: {v:#?}");
            assert!(v.error.is_none() && v.findings.is_empty(), "{label}");
            assert_eq!(v.entities_evaluated, Some(0), "{label}");
        }
    }

    #[test]
    fn blank_lines_around_records_are_tolerated() {
        let out = format!("\n{FINDING}\n\n  \n{DONE_FAIL}\n\n");
        for (label, v) in both(&out) {
            assert_eq!(v.status, VerdictStatus::Fail, "{label}: {v:#?}");
            assert_eq!(v.findings.len(), 1, "{label}");
        }
    }

    #[test]
    fn done_fail_with_findings_is_fail_and_keeps_all_finding_fields() {
        let with_trace =
            r#"{"kind":"finding","entity_id":"e:3","message":"cex","trace":["A","B"]}"#;
        let out = lines(&[FINDING, UNTAGGED_FINDING, with_trace, DONE_FAIL]);
        for (label, v) in both(&out) {
            assert_eq!(v.status, VerdictStatus::Fail, "{label}: {v:#?}");
            assert!(v.error.is_none(), "{label}");
            let ids: Vec<_> = v.findings.iter().map(|f| f.entity_id.as_str()).collect();
            assert_eq!(ids, ["e:1", "e:2", "e:3"], "{label}");
            assert_eq!(v.findings[0].source_file, "a.py", "{label}");
            assert_eq!(v.findings[0].line, 3, "{label}");
            assert_eq!(v.findings[2].message, "cex [trace: A -> B]", "{label}");
            assert_eq!(v.findings[0].rule, "t.rule", "{label}");
        }
    }

    #[test]
    fn lines_after_done_are_invalid_output() {
        let cases = [
            (
                "finding after done",
                lines(&[FINDING, DONE_FAIL, UNTAGGED_FINDING]),
            ),
            ("duplicate done", lines(&[DONE_PASS, DONE_PASS])),
            (
                "duplicate done, mixed status",
                lines(&[DONE_PASS, DONE_FAIL]),
            ),
            ("garbage after done", lines(&[DONE_PASS, "oops not json"])),
        ];
        for (case, out) in cases {
            for (label, v) in both(&out) {
                assert_invalid(
                    &v,
                    "follows the closing `done` record",
                    &format!("{case}/{label}"),
                );
            }
        }
    }

    #[test]
    fn contradictory_done_status_is_invalid_output() {
        for (label, v) in both(&lines(&[FINDING, DONE_PASS])) {
            assert_invalid(&v, "says status \"pass\" but 1 finding(s)", label);
        }
        for (label, v) in both(&lines(&[DONE_FAIL])) {
            assert_invalid(&v, "says status \"fail\" but no findings", label);
        }
    }

    #[test]
    fn bad_done_status_or_shape_is_invalid_output() {
        let cases = [
            (
                r#"{"kind":"done","status":"ok"}"#,
                "must be \"pass\" or \"fail\", got \"ok\"",
            ),
            (
                r#"{"kind":"done","status":"PASS"}"#,
                "must be \"pass\" or \"fail\"",
            ),
            (r#"{"kind":"done"}"#, "malformed `done` record"),
            (
                r#"{"kind":"done","status":true}"#,
                "malformed `done` record",
            ),
            (
                r#"{"kind":"done","status":"pass","extra":1}"#,
                "malformed `done` record",
            ),
        ];
        for (done, needle) in cases {
            for (label, v) in both(&lines(&[done])) {
                assert_invalid(&v, needle, &format!("{done}/{label}"));
            }
        }
    }

    #[test]
    fn unknown_or_non_string_kind_is_invalid_output() {
        let cases = [
            (
                r#"{"kind":"progress","pct":50}"#,
                "unknown record kind \"progress\"",
            ),
            (
                r#"{"kind":"Finding","entity_id":"e","message":"m"}"#,
                "unknown record kind \"Finding\"",
            ),
            (r#"{"kind":7}"#, "`kind` must be a string"),
        ];
        for (rec, needle) in cases {
            for (label, v) in both(&lines(&[rec, DONE_PASS])) {
                assert_invalid(&v, needle, &format!("{rec}/{label}"));
            }
        }
    }

    #[test]
    fn malformed_findings_are_invalid_output() {
        let cases = [
            ("[1,2]", "invalid finding at stdout line 1"),
            (r#"{"entity_id":"e"}"#, "invalid finding at stdout line 1"),
            (
                r#"{"kind":"finding","message":"m"}"#,
                "invalid finding at stdout line 1",
            ),
            ("plain text", "invalid JSONL at stdout line 1"),
        ];
        for (rec, needle) in cases {
            for (label, v) in both(&lines(&[rec, DONE_FAIL])) {
                assert_invalid(&v, needle, &format!("{rec}/{label}"));
            }
        }
    }

    #[test]
    fn invalid_output_message_quotes_a_bounded_excerpt() {
        let long = format!("{{\"kind\":\"zzz\",\"pad\":\"{}\"}}", "é".repeat(5000));
        for (label, v) in both(&lines(&[&long, DONE_PASS])) {
            assert_invalid(&v, "unknown record kind \"zzz\"", label);
            assert!(
                v.error.as_ref().unwrap().stderr_excerpt.len() < 1100,
                "{label}"
            );
        }
        let long_line = "é".repeat(5000);
        for (label, v) in both(&lines(&[&long_line])) {
            assert_invalid(&v, "(truncated)", label);
        }
    }

    #[test]
    fn nonzero_exit_keeps_crash_classification_even_with_a_done_record() {
        let m = manifest(serde_json::json!({
            "kind": "formal",
            "command": ["sh", "-c", format!("printf '%s\\n' '{DONE_PASS}'; exit 3")],
        }));
        let v = run_formal_backend(Path::new("."), &m, &empty_input(), L2Tier::Differential);
        assert_eq!(v.status, VerdictStatus::Error);
        assert_eq!(v.error.as_ref().unwrap().kind, ErrorKind::Crash);
    }

    #[test]
    fn wasm_trap_keeps_crash_classification() {
        let dir = temp_dir();
        std::fs::write(
            dir.join("trap.wat"),
            "(module (func (export \"_start\") unreachable))\n",
        )
        .unwrap();
        let m = manifest(serde_json::json!({"kind": "programmatic", "entry": "trap.wat"}));
        let v = run_wasm_backend(&dir, &m, &empty_input(), L2Tier::Empirical);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(v.status, VerdictStatus::Error);
        assert_eq!(v.error.as_ref().unwrap().kind, ErrorKind::Crash);
    }

    #[test]
    fn wasm_module_that_writes_nothing_is_invalid_output() {
        // A module with a no-op `_start`: the classic silent-crash false PASS.
        let dir = temp_dir();
        std::fs::write(
            dir.join("noop.wat"),
            "(module (func (export \"_start\")))\n",
        )
        .unwrap();
        let m = manifest(serde_json::json!({"kind": "programmatic", "entry": "noop.wat"}));
        let v = run_wasm_backend(&dir, &m, &empty_input(), L2Tier::Empirical);
        let _ = std::fs::remove_dir_all(&dir);
        assert_invalid(&v, "missing closing record", "noop");
    }

    #[test]
    fn formal_non_utf8_stdout_is_not_misreported_as_empty() {
        let m = manifest(serde_json::json!({
            "kind": "formal",
            "command": ["sh", "-c", r#"printf '\377\376\n'"#],
        }));
        let v = run_formal_backend(Path::new("."), &m, &empty_input(), L2Tier::Differential);
        assert_invalid(&v, "invalid JSONL at stdout line 1", "formal-non-utf8");
    }
}

fn tier_verdict(rule: &str, backend: &str, tier: L2Tier, status: VerdictStatus) -> BackendVerdict {
    BackendVerdict {
        backend_id: backend.into(),
        rule: rule.into(),
        regime: Regime::ExactStatic,
        l2_tier: tier,
        status,
        blocking_no_evidence: false,
        findings: vec![],
        error: None,
        blind_spots: vec![],
        entities_evaluated: Some(1),
        coverage_kind: CoverageKind::Entities,
    }
}

fn meta(rule: &str, opaque: bool) -> InvariantMeta {
    InvariantMeta {
        rule: rule.into(),
        summary: "s".into(),
        docs: "d.md".into(),
        docs_package: None,
        opaque,
    }
}

#[test]
fn aggregator_keeps_the_unit_of_the_backend_that_supplied_the_count() {
    let metas = [meta("r.mixed", false)];
    let mut custom = tier_verdict(
        "r.mixed",
        "formal",
        L2Tier::Differential,
        VerdictStatus::Pass,
    );
    custom.entities_evaluated = Some(12);
    let mut declarative = tier_verdict(
        "r.mixed",
        "decl",
        L2Tier::DeclarativeExact,
        VerdictStatus::Pass,
    );

    for (domain, count, expected) in [
        (
            CoverageKind::Tuples,
            Some(2),
            (Some(2), CoverageKind::Tuples),
        ),
        (
            CoverageKind::Global,
            None,
            (Some(12), CoverageKind::Entities),
        ),
    ] {
        declarative.entities_evaluated = count;
        declarative.coverage_kind = domain;
        let mut backends = [custom.clone(), declarative.clone()];
        for _ in 0..2 {
            let result = aggregate_verdicts(&metas, &backends);
            let v = &result[0];
            assert_eq!((v.entities_evaluated, v.coverage_kind), expected);
            for (b, summary) in backends.iter().zip(&v.backends) {
                assert_eq!(summary.coverage_kind, b.coverage_kind);
                assert_eq!(summary.entities_evaluated, b.entities_evaluated);
            }
            backends.reverse();
        }
    }
}

#[test]
fn aggregator_reports_minimum_tier_over_non_skipped_backends() {
    let metas = vec![
        meta("r.mixed", false),
        meta("r.uncert", false),
        meta("r.skipped_weak", false),
        meta("r.decl_only", false),
    ];
    let bvs = vec![
        // Declarative (exact by construction) + certified differential custom backend -> differential
        tier_verdict(
            "r.mixed",
            "decl",
            L2Tier::DeclarativeExact,
            VerdictStatus::Pass,
        ),
        tier_verdict("r.mixed", "wasm", L2Tier::Differential, VerdictStatus::Pass),
        // Declarative + uncertified custom backend -> uncertified (order of verdicts must not matter)
        tier_verdict("r.uncert", "wasm", L2Tier::Uncertified, VerdictStatus::Pass),
        tier_verdict(
            "r.uncert",
            "decl",
            L2Tier::DeclarativeExact,
            VerdictStatus::Pass,
        ),
        // A SKIPPED weaker backend must not drag the tier down
        tier_verdict(
            "r.skipped_weak",
            "decl",
            L2Tier::DeclarativeExact,
            VerdictStatus::Pass,
        ),
        tier_verdict(
            "r.skipped_weak",
            "dyn",
            L2Tier::Uncertified,
            VerdictStatus::Skipped,
        ),
        tier_verdict(
            "r.decl_only",
            "decl",
            L2Tier::DeclarativeExact,
            VerdictStatus::Pass,
        ),
    ];
    let out = aggregate_verdicts(&metas, &bvs);
    assert_eq!(out[0].l2_tier, Some(L2Tier::Differential));
    assert_eq!(out[1].l2_tier, Some(L2Tier::Uncertified));
    assert_eq!(out[2].l2_tier, Some(L2Tier::DeclarativeExact));
    assert_eq!(out[3].l2_tier, Some(L2Tier::DeclarativeExact));

    // Reversed backend order yields the same minimum (no "first backend wins")
    let mut rev = bvs.clone();
    rev.reverse();
    let out_rev = aggregate_verdicts(&metas, &rev);
    for (a, b) in out.iter().zip(out_rev.iter()) {
        assert_eq!(a.l2_tier, b.l2_tier, "rule {}", a.rule);
    }
}

#[test]
fn opaque_rule_without_backend_is_blocking_no_evidence_exit_2() {
    let metas = vec![meta("r.opaque", true), meta("r.plain", false)];
    let out = aggregate_verdicts(&metas, &[]);
    for verdict in &out {
        assert_eq!(verdict.entities_evaluated, None);
        assert_eq!(verdict.coverage_kind, CoverageKind::Unknown);
    }

    assert_eq!(out[0].status, VerdictStatus::NoEvidence);
    assert!(
        out[0].blocking_no_evidence,
        "opaque + no backend must block"
    );
    assert_eq!(out[0].l2_tier, None);
    // Non-opaque rule with zero Back-ends keeps the non-blocking default (ADR-010 §2.4)
    assert_eq!(out[1].status, VerdictStatus::NoEvidence);
    assert!(!out[1].blocking_no_evidence);

    let (_, code) = build_guarantee_report(
        "p".into(),
        vec![out[0].clone()],
        vec!["r.opaque".into()],
        vec![],
    );
    assert_eq!(code, ExitCode::NoEvidence);
    let (_, code_plain) = build_guarantee_report("p".into(), vec![out[1].clone()], vec![], vec![]);
    assert_eq!(code_plain, ExitCode::Pass);

    // Once a backend verdict exists the opaque rule is judged by it
    let with_backend = aggregate_verdicts(
        &metas[..1],
        &[tier_verdict(
            "r.opaque",
            "wasm",
            L2Tier::Uncertified,
            VerdictStatus::Pass,
        )],
    );
    assert_eq!(with_backend[0].status, VerdictStatus::Pass);
    assert!(!with_backend[0].blocking_no_evidence);
    assert_eq!(with_backend[0].l2_tier, Some(L2Tier::Uncertified));
}

// ---------------------------------------------------------------------------------------------
// Binder filter evaluator: boolean values (D1), enum canonicalization (D2), loud rejection (D4)
// ---------------------------------------------------------------------------------------------

const FILTER_MM: &str = r#"
metamodel M {
  enum Status { Active, Pending }
  entity T {
    f?: Int
    g?: Int
    b?: Bool
    e?: Status
    e2?: Status
  }
}
"#;

fn filter_env() -> siv_lang::TypeEnv {
    let file = siv_lang::parse_file("mm.siv", FILTER_MM).unwrap();
    siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap()
}

fn parse_filter_expr(src: &str) -> Expr {
    let src = format!("binder b {{ bind raw.T where {src} as M.T }}");
    let file = siv_lang::parse_file("b.siv", &src).unwrap_or_else(|e| panic!("{e}: {src}"));
    let Declaration::Binder(b) = &file.declarations[0] else {
        unreachable!();
    };
    let siv_ir::ast::BinderItem::Bind(bi) = &b.items[0] else {
        unreachable!();
    };
    bi.filter.clone().unwrap()
}

fn attrs_of(pairs: &[(&str, serde_json::Value)]) -> BTreeMap<String, serde_json::Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

#[test]
fn text_filters_and_sql_agree_on_utf8_empty_needles_and_absent_values() {
    use serde_json::json;
    let words = [
        "",
        "x",
        "xy",
        "xyx",
        "ž🐋",
        "🐋",
        "x🐋z",
        "a\0x",
        "\0",
        "\u{10ffff}",
        "é",
        "e\u{301}",
        "A'B",
        "a%b",
        "a_b",
        "a*b",
        "yX",
    ];
    let mut store = FactStore::open_in_memory().unwrap();
    let mut input = String::new();
    for (i, word) in words.iter().enumerate() {
        input += &format!(
            "{}\n",
            json!({"kind":"entity","id":format!("id{i:02}"),"type":"M.T","attrs":{"tag":word},"source_file":"sample","line":i+1})
        );
    }
    for (id, attrs) in [("missing", json!({})), ("null", json!({"tag":null}))] {
        input += &format!(
            "{}\n",
            json!({"kind":"entity","id":id,"type":"M.T","attrs":attrs,"source_file":"sample","line":1})
        );
    }
    ingest_jsonl(&mut store, Cursor::new(input), "test", "f").unwrap();
    let model = "metamodel M { entity T { tag?: String } }";
    let mm = siv_lang::parse_file("m.siv", model).unwrap();
    let env = siv_lang::typecheck_files(&[mm]).unwrap();
    project_binder_to_sqlite(&mut store, &env, &empty_binder()).unwrap();

    for op in ["starts_with", "ends_with", "contains"] {
        for needle in words {
            let sql = format!(
                r#"{model}
            rule check_tag on M {{ summary "s" docs "d" invariant {{
                for t: T when has(t.tag) forbid {op}(t.tag, "{needle}")
            }} }}"#
            );
            let file = siv_lang::parse_file("match.siv", &sql).unwrap();
            let checked = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
            let merged = merge_l0_package(&checked, &[file]).unwrap();
            let verdict =
                eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
            let filter = parse_filter_expr(&format!(r#"{op}(tag, "{needle}")"#));
            let mut expected = Vec::new();
            for (i, word) in words.iter().enumerate() {
                let matched = match op {
                    "starts_with" => word.starts_with(needle),
                    "ends_with" => word.ends_with(needle),
                    _ => word.contains(needle),
                };
                if matched {
                    expected.push(format!("id{i:02}"));
                }
                let attrs = attrs_of(&[("tag", json!(word))]);
                assert_eq!(
                    siv_runner::eval_attr_filter(&env, &filter, &attrs).unwrap(),
                    matched,
                    "{op}({word:?}, {needle:?})"
                );
            }
            for absent in [attrs_of(&[]), attrs_of(&[("tag", json!(null))])] {
                assert!(!siv_runner::eval_attr_filter(&env, &filter, &absent).unwrap());
            }
            let found: Vec<_> = verdict
                .findings
                .iter()
                .map(|f| f.entity_id.clone())
                .collect();
            assert_eq!(found, expected, "{op} {needle:?}");
            assert_eq!(verdict.status, VerdictStatus::Fail);
        }
    }
    let attrs = attrs_of(&[("tag", json!("abc"))]);
    for valid in [
        r#"not starts_with(tag,"b")"#,
        r#"contains(t.tag,"b") == true"#,
    ] {
        assert!(siv_runner::eval_attr_filter(&env, &parse_filter_expr(valid), &attrs).unwrap());
    }
    for bad in [
        r#"starts_with(tag)"#,
        r#"contains(tag, tag)"#,
        r#"ends_with(4, "x")"#,
        r#"contains(tag, 1)"#,
    ] {
        assert!(
            siv_runner::eval_attr_filter(&env, &parse_filter_expr(bad), &attrs).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn filter_boolean_expressions_are_comparison_operands() {
    use serde_json::json;
    let env = filter_env();
    let eval = |filter: &str, attrs: &BTreeMap<String, serde_json::Value>| {
        siv_runner::eval_attr_filter(&env, &parse_filter_expr(filter), attrs).unwrap()
    };
    let present = attrs_of(&[("f", json!(7)), ("g", json!(1))]);
    let absent = attrs_of(&[]);
    let null = attrs_of(&[("f", serde_json::Value::Null)]);

    // `has(..)` is a Bool value (D1): it used to be a non-value, so both of these were false.
    assert!(eval("has(t.f) == true", &present));
    assert!(!eval("has(t.f) == true", &absent));
    assert!(eval("has(t.f) == false", &absent));
    assert!(eval("has(t.f) == false", &null));
    assert!(!eval("has(t.f) == false", &present));
    assert!(eval("has(t.f) != false", &present));
    assert!(eval("has(t.f) != true", &absent));
    assert!(eval("true == has(t.f)", &present));
    assert!(eval("false == has(t.f)", &absent));
    // formula == formula
    assert!(eval("has(t.f) == has(t.g)", &present));
    assert!(!eval("has(t.f) == has(t.g)", &attrs_of(&[("f", json!(1))])));
    assert!(eval("has(t.f) != has(t.g)", &attrs_of(&[("f", json!(1))])));
    // nested boolean expressions and comparisons as operands
    assert!(eval("(f > 1) == true", &present));
    assert!(eval("(f > 1) == false", &absent));
    assert!(eval("(f > 1) == (g > 1)", &absent));
    assert!(!eval("(f > 1) == (g > 1)", &present));
    assert!(eval("(has(t.f) and has(t.g)) == true", &present));
    assert!(eval("not has(t.f) == true", &absent));
    assert!(eval("(has(t.f) or has(t.g)) == false", &absent));
    // An absent Bool attribute compared with a formula is `false`, as in rules.
    assert!(eval("b == has(t.f)", &absent));
    assert!(!eval("b == has(t.f)", &present));
    assert!(eval(
        "b == has(t.f)",
        &attrs_of(&[("b", json!(true)), ("f", json!(1))])
    ));
    // Plain attribute comparisons keep their bivalued semantics.
    assert!(!eval("b == false", &absent));
    assert!(eval("b == false", &attrs_of(&[("b", json!(false))])));
}

#[test]
fn filter_evaluator_rejects_constructs_it_cannot_run_instead_of_returning_false() {
    let env = filter_env();
    let attrs = attrs_of(&[("f", serde_json::json!(1))]);
    for filter in [
        "exists u: M.T where u.f > 0",
        "not exists u: M.T where u.f > 0",
        "count(u: M.T) == 0",
        "sum(u.f for u: M.T) == 0",
        "acyclic(calls)",
        "t.link(t)",
        "t.reaches(t)",
        "f in []",
        "f > 0 implies g > 0",
        "f",
        "f == [1, 2]",
        "(f > 0) + 1 == 2",
    ] {
        // These parse as binder filters (the parser has no notion of "filter").
        let expr = parse_filter_expr(filter);
        let err = siv_runner::eval_attr_filter(&env, &expr, &attrs)
            .expect_err(&format!("`{filter}` must not evaluate"));
        assert!(
            matches!(err, siv_runner::RunnerError::UnsupportedFilter(_)),
            "`{filter}`: {err:?}"
        );
        assert!(
            siv_runner::validate_attr_filter(&expr).is_err(),
            "`{filter}`"
        );
    }
    // The supported constructs still evaluate.
    for filter in [
        "f == 1",
        "f in [1, 2]",
        "f + 1 == 2 and not has(t.g)",
        "2 * f >= 2 or g < 0",
        "e in [Status.Active, Status.Pending] or true",
    ] {
        assert!(
            siv_runner::validate_attr_filter(&parse_filter_expr(filter)).is_ok(),
            "`{filter}`"
        );
    }
}

fn entity_line(id: &str, ty: &str, attrs: serde_json::Value) -> String {
    serde_json::json!({
        "kind": "entity", "id": id, "type": ty, "attrs": attrs,
        "source_file": "f.json", "line": 1
    })
    .to_string()
}

fn project_with(
    env: &siv_lang::TypeEnv,
    binder_src: &str,
    facts: &[String],
) -> (FactStore, siv_runner::ProjectionResult) {
    let (store, projection) = try_project_with(env, binder_src, facts);
    (store, projection.unwrap())
}

fn projection_error(env: &siv_lang::TypeEnv, binder_src: &str, facts: &[String]) -> String {
    let (_, projection) = try_project_with(env, binder_src, facts);
    projection.unwrap_err().to_string()
}

fn try_project_with(
    env: &siv_lang::TypeEnv,
    binder_src: &str,
    facts: &[String],
) -> (FactStore, siv_runner::Result<siv_runner::ProjectionResult>) {
    let file = siv_lang::parse_file("b.siv", binder_src).unwrap();
    let Declaration::Binder(decl) = &file.declarations[0] else {
        unreachable!();
    };
    let (binder, _) = siv_pkg::flatten_binder(
        std::path::Path::new("."),
        std::path::Path::new("siv/binder.siv"),
        decl,
        &BTreeMap::new(),
    )
    .unwrap();
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(facts.join("\n")), "ext", "f.json").unwrap();
    let proj = project_binder_to_sqlite(&mut store, env, &binder);
    (store, proj)
}

fn stored_attr(store: &FactStore, id: &str, attr: &str) -> Option<String> {
    store
        .connection()
        .query_row(
            "SELECT val_text FROM mm_attrs WHERE entity_id = ?1 AND attr_name = ?2",
            [id, attr],
            |r| r.get(0),
        )
        .ok()
}

#[test]
fn enum_attributes_are_stored_in_one_canonical_spelling() {
    let env = filter_env();
    // Directly typed facts and facts that reach `M.T` through a binding, in every spelling.
    let facts = vec![
        entity_line(
            "direct",
            "M.T",
            serde_json::json!({"e": "Active", "e2": "Status.Active"}),
        ),
        entity_line(
            "bound",
            "raw.T",
            serde_json::json!({"e": "M.Status.Active", "e2": "Active"}),
        ),
    ];
    let (store, proj) = project_with(&env, "binder b { bind sel: raw.T as M.T }", &facts);
    assert!(
        proj.data_quality_errors.is_empty(),
        "{:?}",
        proj.data_quality_errors
    );
    for id in ["direct", "bound"] {
        for attr in ["e", "e2"] {
            assert_eq!(
                stored_attr(&store, id, attr).as_deref(),
                Some("Active"),
                "{id}.{attr}"
            );
        }
    }
}

#[test]
fn enum_attribute_equality_holds_across_spellings_in_rules_and_filters() {
    let env = filter_env();
    let rule_src = r#"
rule m.eq on M {
  summary "s"
  docs "d"
  invariant { for t: T assert has(t.e) and has(t.e2) and t.e == t.e2 }
}
"#;
    let file = siv_lang::parse_file("r.siv", &format!("{FILTER_MM}\n{rule_src}")).unwrap();
    let env_with_rule = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env_with_rule, &[file]).unwrap();

    let facts = vec![
        entity_line(
            "same",
            "raw.T",
            serde_json::json!({"e": "Active", "e2": "Status.Active"}),
        ),
        entity_line(
            "other",
            "raw.T",
            serde_json::json!({"e": "Active", "e2": "Status.Pending"}),
        ),
    ];
    // The filter sees the canonical spelling: `e == e2` selects only `same`.
    let (mut store, proj) = project_with(
        &env,
        "binder b { bind sel: raw.T where e == e2 as M.T }",
        &facts,
    );
    assert!(proj.data_quality_errors.is_empty());
    let members: Vec<String> = store
        .connection()
        .prepare("SELECT entity_id FROM mm_members WHERE canonical_type = 'M.T'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(members, vec!["same".to_string()]);
    let verdict =
        eval_declarative_rule(store.connection_mut(), &merged, &merged.rules[0], "s").unwrap();
    assert_eq!(verdict.status, VerdictStatus::Pass);

    // The same two entities as directly typed facts: SQL compares the stored text.
    let facts = vec![
        entity_line(
            "same",
            "M.T",
            serde_json::json!({"e": "Status.Active", "e2": "M.Status.Active"}),
        ),
        entity_line(
            "other",
            "M.T",
            serde_json::json!({"e": "Active", "e2": "Pending"}),
        ),
    ];
    let (store, _) = project_with(&env, "binder b { }", &facts);
    let verdict =
        eval_declarative_rule(store.connection(), &merged, &merged.rules[0], "s").unwrap();
    assert_eq!(verdict.status, VerdictStatus::Fail);
    assert_eq!(verdict.findings.len(), 1);
    assert_eq!(verdict.findings[0].entity_id, "other");
}

#[test]
fn invalid_enum_spellings_are_not_canonicalized_and_stay_data_quality_errors() {
    let env = filter_env();
    let facts = vec![
        entity_line("bad_variant", "M.T", serde_json::json!({"e": "Bogus"})),
        entity_line(
            "wrong_enum",
            "M.T",
            serde_json::json!({"e": "Other.Active"}),
        ),
    ];
    let (store, proj) = project_with(&env, "binder b { }", &facts);
    assert_eq!(
        stored_attr(&store, "bad_variant", "e").as_deref(),
        Some("Bogus")
    );
    assert_eq!(
        stored_attr(&store, "wrong_enum", "e").as_deref(),
        Some("Other.Active")
    );
    assert_eq!(proj.data_quality_errors.len(), 1);
    assert_eq!(proj.data_quality_errors[0].field, "e");
    assert_eq!(proj.data_quality_errors[0].count, 2);
}

#[test]
fn canonicalize_entity_enum_attrs_only_touches_enum_typed_fields() {
    use serde_json::json;
    let env = filter_env();
    let attrs = attrs_of(&[
        ("e", json!("Status.Pending")),
        ("e2", json!("M.Status.Active")),
        ("name", json!("Status.Pending")),
        ("f", json!(3)),
    ]);
    let out = siv_runner::canonicalize_entity_enum_attrs(&env, &["M.T".to_string()], &attrs);
    assert_eq!(out["e"], json!("Pending"));
    assert_eq!(out["e2"], json!("Active"));
    assert_eq!(out["name"], json!("Status.Pending"));
    assert_eq!(out["f"], json!(3));
    // Unknown types change nothing.
    assert_eq!(
        siv_runner::canonicalize_entity_enum_attrs(&env, &["Nope.T".to_string()], &attrs),
        attrs
    );
    // The one definition of a valid spelling.
    assert_eq!(
        env.canonical_enum_variant("M.Status", "Active"),
        Some("Active")
    );
    assert_eq!(
        env.canonical_enum_variant("M.Status", "Status.Active"),
        Some("Active")
    );
    assert_eq!(
        env.canonical_enum_variant("M.Status", "M.Status.Active"),
        Some("Active")
    );
    assert_eq!(env.canonical_enum_variant("M.Status", "Other.Active"), None);
    assert_eq!(env.canonical_enum_variant("M.Status", "Status.Nope"), None);
    assert_eq!(env.canonical_enum_variant("M.Nope", "Active"), None);
}

/// The Bool coercion of `==`/`!=` against a formula is local to its link of a comparison chain:
/// `has(t.f) == b == false` means `has(t.f) == b and b == false`, and the second link compares an
/// absent attribute, which is false (as in rules).
#[test]
fn filter_chain_coercion_does_not_leak_into_the_next_link() {
    use serde_json::json;
    let env = filter_env();
    let eval = |filter: &str, attrs: &BTreeMap<String, serde_json::Value>| {
        siv_runner::eval_attr_filter(&env, &parse_filter_expr(filter), attrs).unwrap()
    };
    let absent = attrs_of(&[]);
    assert!(!eval("has(t.f) == b == false", &absent));
    assert_eq!(
        eval("has(t.f) == b == false", &absent),
        eval("has(t.f) == b and b == false", &absent)
    );
    // With `b` present the chain holds exactly when both links do.
    assert!(eval(
        "has(t.f) == b == false",
        &attrs_of(&[("b", json!(false))])
    ));
    assert!(!eval(
        "has(t.f) == b == true",
        &attrs_of(&[("b", json!(false))])
    ));
}

const STRING_VS_ENUM_MM: &str = r#"
metamodel Source {
  entity E { state: String }
}
metamodel M {
  enum Status { Active, Pending }
  entity T { state: Status }
}
"#;

/// Enum canonicalization follows the types an entity actually belongs to: a binding that never
/// matches must not rewrite a field its own type declares as `String`, and a field that is
/// `String` in one of the entity's types keeps its raw value.
#[test]
fn unmatched_bindings_never_rewrite_attributes() {
    let file = siv_lang::parse_file("mm.siv", STRING_VS_ENUM_MM).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let facts = vec![
        entity_line(
            "direct",
            "Source.E",
            serde_json::json!({"state": "M.Status.Active"}),
        ),
        entity_line(
            "raw",
            "raw.T",
            serde_json::json!({"state": "Status.Active"}),
        ),
    ];
    let (store, _) = project_with(
        &env,
        "binder b {\n  bind never: Source.E where false as M.T\n  bind sel: raw.T as M.T\n}",
        &facts,
    );
    assert_eq!(
        stored_attr(&store, "direct", "state").as_deref(),
        Some("M.Status.Active"),
        "a String attribute must keep its raw value when the enum-typed binding does not match"
    );
    assert_eq!(
        stored_attr(&store, "raw", "state").as_deref(),
        Some("Active"),
        "an entity classified into M.T stores the canonical variant"
    );
}

#[test]
fn projection_follows_chains_and_cycles_once_per_edge_and_types_every_target() {
    let file = siv_lang::parse_file(
        "graph.siv",
        r#"
metamodel M {
  entity Node {}
  subset Special of Node
  relation Node.start(Node)
  relation Node.left(Node)
  relation Node.right(Node)
  relation Special.blocked(Special)
}
rule check.block on M {
  summary "No blocked edges"
  docs "help.md"
  invariant { for x: Special, y: Special forbid x.blocked(y) }
}
"#,
    )
    .unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let model = merge_l0_package(&env, &[file]).unwrap();
    let mut binder = empty_binder();
    for (source, target) in [
        ("M.Special.blocked", "M.Node.start"),
        ("Node.left", "M.Special.blocked"),
        ("M.Node.right", "M.Special.blocked"),
        ("M.Node.start", "M.Node.left"),
        ("M.Node.start", "M.Node.right"),
        ("raw.Graph.edge", "M.Node.start"),
    ] {
        binder
            .relation_bindings
            .push(siv_ir::ir::ResolvedRelationBinding {
                source_relation: source.into(),
                targets: vec![target.into()],
                defined_in: Default::default(),
            });
    }
    for source in ["raw.Graph.edge", "M.Node.start", "Node.start", "start"] {
        let mut store = FactStore::open_in_memory().unwrap();
        let input = r#"{"kind":"entity","id":"a","type":"M.Special"}
{"kind":"entity","id":"b","type":"M.Special"}
{"kind":"relation","name":"SOURCE","from":"a","to":"b"}"#
            .replace("SOURCE", source);
        ingest_jsonl(&mut store, Cursor::new(input), "graph", "file").unwrap();
        let proj = project_binder_to_sqlite(&mut store, &env, &binder).unwrap();
        assert_eq!(proj.projected_relations, 4, "{source}");
        let result =
            eval_declarative_rule(store.connection(), &model, &model.rules[0], "no edges").unwrap();
        assert_eq!(result.status, VerdictStatus::Fail, "{source}");
    }
}

#[test]
fn qualified_edges_do_not_leak_between_receivers_with_the_same_method() {
    let file = siv_lang::parse_file(
        "graph.siv",
        r#"
metamodel M {
  entity Node {}
  subset Other of Node
  relation Node.blocked(Node)
  relation Other.blocked(Node)
}
"#,
    )
    .unwrap();
    let env = siv_lang::typecheck_files(&[file]).unwrap();
    for source in ["M.Other.blocked", "Other.blocked", "blocked"] {
        let mut store = FactStore::open_in_memory().unwrap();
        let input = r#"{"kind":"entity","id":"a","type":"M.Other"}
{"kind":"relation","name":"SOURCE","from":"a","to":"a"}"#
            .replace("SOURCE", source);
        ingest_jsonl(&mut store, Cursor::new(input), "graph", "file").unwrap();
        let result = project_binder_to_sqlite(&mut store, &env, &empty_binder());
        if source == "blocked" {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("ambiguous relation")
            );
        } else {
            assert_eq!(result.unwrap().projected_relations, 1);
            let canon: String = store
                .connection()
                .query_row("SELECT canonical_rel FROM mm_rels", [], |row| row.get(0))
                .unwrap();
            assert_eq!(canon, "M.Other.blocked");
        }
    }
}

fn write_demo_alias_project(tmp: &std::path::Path) -> PathBuf {
    let rs = tmp.join("rs");
    let ext = tmp.join("ext");
    let proj = tmp.join("project");
    std::fs::create_dir_all(rs.join("rules")).unwrap();
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::create_dir_all(proj.join("dir_a")).unwrap();
    std::fs::create_dir_all(proj.join("dir_b")).unwrap();

    std::fs::write(
        rs.join("siv.ruleset.toml"),
        "[package]\nname = \"demo-rs\"\nversion = \"0.1.0\"\n[ruleset]\nmetamodel = \"m.siv\"\nrules = [\"rules/r.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        rs.join("m.siv"),
        "metamodel M {\n  entity Item {\n    v: Int\n  }\n}\n",
    )
    .unwrap();
    std::fs::write(
        rs.join("rules/r.siv"),
        "rule demo.positive on M {\n  summary \"positive\"\n  docs \"d.md\"\n  invariant { for i: Item assert i.v > 0 }\n}\n\
         rule demo.small on M {\n  summary \"small\"\n  docs \"d.md\"\n  invariant { for i: Item assert i.v < 100 }\n}\n",
    )
    .unwrap();

    // Minimal zero-dependency Python extractor reading payload v1 `targets[].files`.
    std::fs::write(
        ext.join("schema.siv"),
        "metamodel raw { entity Item { v: Int } }",
    )
    .unwrap();
    std::fs::write(
        ext.join("siv.extractor.toml"),
        "[package]\nname = \"demo-ext\"\nversion = \"0.1.0\"\n\n[extractor]\ndependencies = []\ncache_scope = \"per_file\"\nfile_patterns = [\"**/*.txt\"]\ncommand = [\"python3\", \"extract.py\"]\n",
    )
    .unwrap();
    std::fs::write(
        ext.join("extract.py"),
        r#"import json, os, sys
payload = json.load(sys.stdin)
root = payload["project_root"]
print(json.dumps({"kind": "header", "schema_version": 1}))
for target in payload["targets"]:
    for path in target["files"]:
        rel = os.path.relpath(path, root).replace("\\", "/")
        val = int(open(path, encoding="utf-8").read().strip())
        print(json.dumps({
            "kind": "entity",
            "id": f"item:{rel}",
            "type": "raw.Item",
            "attrs": {"v": val},
            "source_file": rel,
            "line": 1,
        }))
"#,
    )
    .unwrap();

    std::fs::write(proj.join("dir_a/a.txt"), "10\n").unwrap();
    std::fs::write(proj.join("dir_b/b.txt"), "20\n").unwrap();
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[rulesets]\ndemo-rs = { path = \"../../rs\" }\n\n[extractors]\ndemo = { path = \"../../ext\" }\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.demo]\ntargets = [\"dir_a\", \"dir_b\"]\ntrusted = true\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset app {\n  use demo.positive\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder app {\n  bind items: raw.Item as M.Item\n}\n",
    )
    .unwrap();
    proj
}

#[test]
fn duplicate_extractor_alias_fails_closed_without_mutating_or_pruning_fact_store() {
    let tmp = std::env::temp_dir().join(format!("siv_dup_alias_preserve_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = write_demo_alias_project(&tmp);

    // 1. Normal single-alias multi-target run extracts both directories and populates the cache.
    let report = siv_runner::run_project(&siv_runner::RunOptions::new(&proj))
        .expect("single alias with multiple targets must succeed");
    assert_eq!(report.exit_code, ExitCode::Pass, "{report:#?}");
    assert_eq!(report.verdicts[0].entities_evaluated, Some(2));

    // The independent manual producer supplies the model type directly.
    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    std::fs::write(
        proj.join("siv/ingest/manual-ext.siv"),
        "metamodel M { entity Item { v: Int } }",
    )
    .unwrap();
    // Add a manual scope too and snapshot exact store state before the bad config.
    let db_path = FactStore::default_db_path(&proj);
    let snapshot = {
        let mut store = FactStore::open(&db_path).unwrap();
        ingest_jsonl(
            &mut store,
            Cursor::new(
                r#"{"kind":"entity","id":"item:manual","type":"M.Item","attrs":{"v":5},"source_file":"manual.txt","line":1}"#,
            ),
            "manual-ext",
            "manual.txt",
        )
        .unwrap();
        let cache_count: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM cache_entries", [], |r| r.get(0))
            .unwrap();
        (store.stats().unwrap(), cache_count)
    };
    assert_eq!(snapshot.0.total_entities, 3);
    assert_eq!(snapshot.0.entities_by_extractor.get("demo-ext"), Some(&2));
    assert_eq!(snapshot.0.entities_by_extractor.get("manual-ext"), Some(&1));

    // 2. Ambiguous two-alias configuration for the same `[package].name` fails closed before
    //    opening, mutating, or pruning `.siv/cache/facts.db`.
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[rulesets]\ndemo-rs = { path = \"../../rs\" }\n\n[extractors]\ndemo_a = { path = \"../../ext\" }\ndemo_b = { path = \"../../ext\" }\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.demo_a]\ntargets = [\"dir_a\"]\ntrusted = true\n\n[extractors.demo_b]\ntargets = [\"dir_b\"]\ntrusted = true\n",
    )
    .unwrap();
    let err = siv_runner::run_project(&siv_runner::RunOptions::new(&proj))
        .expect_err("ambiguous extractor aliases must fail closed");
    assert_eq!(err.exit_code, ExitCode::Error);
    assert!(err.message.contains("demo-ext"), "{}", err.message);
    assert!(err.message.contains("demo_a"), "{}", err.message);
    assert!(err.message.contains("demo_b"), "{}", err.message);
    assert!(err.message.contains("targets"), "{}", err.message);

    // Verify FactStore was neither mutated nor pruned.
    let after = {
        let store = FactStore::open(&db_path).unwrap();
        let cache_count: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM cache_entries", [], |r| r.get(0))
            .unwrap();
        (store.stats().unwrap(), cache_count)
    };
    assert_eq!(
        after, snapshot,
        "FactStore must remain completely untouched after rejecting ambiguous aliases"
    );

    // 3. Restoring the single-alias multi-target config runs cleanly and sees all facts.
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[rulesets]\ndemo-rs = { path = \"../../rs\" }\n\n[extractors]\ndemo = { path = \"../../ext\" }\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.demo]\ntargets = [\"dir_a\", \"dir_b\"]\ntrusted = true\n",
    )
    .unwrap();
    let recovered = siv_runner::run_project(&siv_runner::RunOptions::new(&proj))
        .expect("restored valid config must run cleanly");
    assert_eq!(recovered.exit_code, ExitCode::Pass, "{recovered:#?}");
    assert_eq!(recovered.verdicts[0].entities_evaluated, Some(3));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn multiple_ruleset_blocks_fail_closed_in_run_project_without_mutating_fact_store() {
    let tmp =
        std::env::temp_dir().join(format!("siv_multi_ruleset_preserve_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = write_demo_alias_project(&tmp);

    // Populate FactStore with a valid single-block ruleset first.
    let report = siv_runner::run_project(&siv_runner::RunOptions::new(&proj)).unwrap();
    assert_eq!(report.exit_code, ExitCode::Pass);
    let db_path = FactStore::default_db_path(&proj);
    let before = FactStore::open(&db_path).unwrap().stats().unwrap();

    // Two distinct `ruleset` blocks in `siv/ruleset.siv` must fail closed before touching the store.
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset first {\n  use demo.positive\n}\nruleset second {\n  use demo.small\n}\n",
    )
    .unwrap();
    let err = siv_runner::run_project(&siv_runner::RunOptions::new(&proj))
        .expect_err("multiple ruleset blocks must fail closed");
    assert_eq!(err.exit_code, ExitCode::Error);
    assert!(err.message.contains("first"), "{}", err.message);
    assert!(err.message.contains("second"), "{}", err.message);

    let after = FactStore::open(&db_path).unwrap().stats().unwrap();
    assert_eq!(after, before);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn run_project_fails_closed_on_missing_or_broken_intermediate_target_preserving_sqlite_and_alias() {
    let tmp = std::env::temp_dir().join(format!("siv_target_inacc_run_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = write_demo_alias_project(&tmp);

    // 1. Valid two-target run populates `.siv/cache/facts.db`.
    let opts = siv_runner::RunOptions::new(&proj);
    let report = siv_runner::run_project(&opts).expect("valid targets must pass");
    assert_eq!(report.exit_code, ExitCode::Pass);
    assert_eq!(report.verdicts[0].entities_evaluated, Some(2));
    let db_path = FactStore::default_db_path(&proj);
    let before = FactStore::open(&db_path).unwrap().stats().unwrap();

    // 2. Broken intermediate symlink alongside valid `dir_a` fails closed (exit 3), naming both
    //    the runtime alias `[extractors.demo]` and extractor package `demo-ext`, preserving SQLite.
    std::os::unix::fs::symlink(proj.join("missing_target"), proj.join("broken_link")).unwrap();
    for bad_target in ["broken_link/sub", "dir_b_typo"] {
        std::fs::write(
            proj.join("siv/runtime.toml"),
            format!("[extractors.demo]\ntargets = [\"dir_a\", \"{bad_target}\"]\ntrusted = true\n"),
        )
        .unwrap();
        let err = siv_runner::run_project(&opts)
            .expect_err(&format!("{bad_target}: must not silently PASS"));
        assert_eq!(err.exit_code, ExitCode::Error);
        assert!(err.message.contains("[extractors.demo]"), "{}", err.message);
        assert!(err.message.contains("demo-ext"), "{}", err.message);
        assert_eq!(FactStore::open(&db_path).unwrap().stats().unwrap(), before);
    }

    // 3. Deliberately removing `dir_b` from `runtime.toml` succeeds and prunes only `dir_b`.
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.demo]\ntargets = [\"dir_a\"]\ntrusted = true\n",
    )
    .unwrap();
    let after_remove = siv_runner::run_project(&opts).expect("deliberate config removal works");
    assert_eq!(after_remove.exit_code, ExitCode::Pass);
    assert_eq!(after_remove.verdicts[0].entities_evaluated, Some(1));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn exists_type_and_parameter_scale_match_expanded_rules_in_sql() {
    let src = r#"
metamodel M { entity Task { cost: Int } }
rule m.compact(rate: Int = 2) on M {
  summary "bounded tasks" docs "d"
  invariant { assert exists(M.Task) and rate * count(t: Task) <= 3 }
}
rule m.expanded on M {
  summary "bounded tasks" docs "d"
  invariant { assert (exists t: Task where true) and 2 * count(t: Task) <= 3 }
}
"#;
    let file = siv_lang::parse_file("linear.siv", src).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    assert_eq!(merged.rules.len(), 2);
    for (count, expected) in [
        (0, VerdictStatus::Fail),
        (1, VerdictStatus::Pass),
        (2, VerdictStatus::Fail),
    ] {
        let mut store = FactStore::open_in_memory().unwrap();
        let facts: String = (0..count)
            .map(|index| format!("{{\"kind\":\"entity\",\"id\":\"t{index}\",\"type\":\"M.Task\",\"attrs\":{{\"cost\":1}},\"source_file\":\"a\",\"line\":1}}\n"))
            .collect();
        ingest_jsonl(&mut store, Cursor::new(facts), "test", "facts.jsonl").unwrap();
        project_binder_to_sqlite(&mut store, &env, &empty_binder()).unwrap();
        for rule in &merged.rules {
            let verdict = eval_declarative_rule(store.connection(), &merged, rule, "s").unwrap();
            assert_eq!(verdict.status, expected, "{} with {count} tasks", rule.name);
        }
    }
}
