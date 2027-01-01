use siv_ir::ast::{Declaration, OpaqueRuleDecl, RuleDecl};
use siv_lang::{parse_file, typecheck_files};
use siv_solver::analyzer::analyze_runtime_l1;
use siv_solver::{
    FindingKind, FindingSeverity, SolverConfig, SolverError, VerificationLevel, analyze_model,
    check_can_exist, merge_l0_package, merge_l1_project, synthesize_models,
};
use std::path::PathBuf;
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

fn golden_project() -> siv_pkg::LoadedProject {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/golden-set/project");
    siv_pkg::load_project(&root).expect("golden set should load")
}

// Recreate the original conflicting policy, which banned even mandatory purges.
// Re-resolve the amended source so lowering never reuses the new guard.
fn conflicting_golden_project() -> siv_pkg::LoadedProject {
    let mut project = golden_project();
    let mut files = Vec::new();
    for package in project.rulesets.values_mut() {
        for file in &mut package.files {
            for declaration in &mut file.declarations {
                if let Declaration::Rule(rule) = declaration
                    && rule.name.as_dotted() == "multi_tenant.no_physical_delete"
                {
                    assert!(rule.invariant.when.take().is_some());
                }
            }
            files.push(file.clone());
        }
    }
    project.type_env = typecheck_files(&files).unwrap();
    project
        .resolved_binder
        .bindings
        .retain(|b| !b.targets.iter().any(|t| t == "DataModel.PurgeEligible"));
    project
}

fn golden_model(project: &siv_pkg::LoadedProject) -> siv_solver::MergedModel {
    let mut all_rules: Vec<RuleDecl> = Vec::new();
    let mut all_opaques: Vec<OpaqueRuleDecl> = Vec::new();
    for rs in project.rulesets.values() {
        for f in &rs.files {
            for d in &f.declarations {
                match d {
                    Declaration::Rule(r) => all_rules.push(r.clone()),
                    Declaration::OpaqueRule(o) => all_opaques.push(o.clone()),
                    _ => {}
                }
            }
        }
    }

    merge_l1_project(
        &project.type_env,
        &all_rules,
        &all_opaques,
        project.ruleset.as_ref(),
        &project.resolved_binder,
        project.exceptions.as_ref(),
    )
    .expect("model merge should succeed")
}

// Under ADR-008, L1 looks for *some* witness for the purge guard. Probe two
// specific invoices too, including one named by a narrow runtime exception.
fn assert_expired_invoices(
    model: &siv_solver::MergedModel,
    cfg: &SolverConfig,
    expected: [bool; 2],
) {
    for (path, allowed) in ["only-one.pdf", "other.pdf"].into_iter().zip(expected) {
        let source = format!(
            r#"
scenario expired on StorageAsset expect pass {{
  StoredFile invoice {{ path: "invoices/{path}", status: Lifecycle.ExpiredRetention }}
}}
"#
        );
        let file = parse_file("expired.siv", &source).unwrap();
        let Declaration::Scenario(scenario) = &file.declarations[0] else {
            panic!("expected scenario");
        };
        let result = check_can_exist(model, scenario, cfg).unwrap();
        assert!(!result.inconclusive, "{path}: {result:?}");
        assert_eq!(result.can_exist, allowed, "{path}: {result:?}");
    }
}

#[test]
fn golden_set_without_exception_catches_l1_collision_on_invoice_pdfs() {
    if !require_z3() {
        return;
    }
    let mut project = conflicting_golden_project();
    project.exceptions = None;
    let model = golden_model(&project);
    let cfg = SolverConfig {
        scope: 4,
        ..Default::default()
    };
    let report = analyze_model(&model, VerificationLevel::L1, &cfg).expect("Z3 should run");
    let runtime = analyze_runtime_l1(&model, &cfg, None).unwrap();
    assert_eq!(runtime.findings, report.findings);
    assert!(report.has_failures(false));

    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::GlobalUnsat)
    );
    assert_expired_invoices(&model, &cfg, [false, false]);

    let collision = report
        .findings
        .iter()
        .find(|f| f.kind == FindingKind::DeadAntecedent && f.subject.contains("invoice_pdfs"))
        .expect("should report vacuous-truth collision on invoice_pdfs");

    assert_eq!(collision.severity, FindingSeverity::Fail);
    assert!(
        collision
            .unsat_core
            .iter()
            .any(|c| c == "rule:multi_tenant.no_physical_delete"),
        "unsat core should include no_physical_delete: {:?}",
        collision.unsat_core
    );
    assert!(
        collision
            .unsat_core
            .iter()
            .any(|c| c == "rule:retention.purge_expired"),
        "unsat core should include purge_expired: {:?}",
        collision.unsat_core
    );
    assert!(
        collision
            .unsat_core
            .iter()
            .any(|c| c.contains("PurgeJob.purges->DataModel.Operation.deletes")),
        "unsat core should include relation binding: {:?}",
        collision.unsat_core
    );
}

#[test]
fn golden_set_explicit_retention_policy_passes_l1_without_exceptions() {
    if !require_z3() {
        return;
    }
    let model = golden_model(&golden_project());
    let cfg = SolverConfig {
        scope: 4,
        ..Default::default()
    };
    let report = analyze_model(&model, VerificationLevel::L1, &cfg).expect("Z3 should run");
    assert!(
        !report.has_failures(true),
        "expected clean PASS with zero warnings, got: {:?}",
        report.findings
    );
    assert_eq!(report.rules_checked, 4);
    assert_expired_invoices(&model, &cfg, [true, true]);
    assert_eq!(report.exceptions_checked, 0);
}

#[test]
fn runtime_exceptions_cannot_repair_an_impossible_retention_obligation() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 4,
        ..Default::default()
    };
    let mut project = conflicting_golden_project();
    for guard in [
        "status == Lifecycle.Active",
        "status == Lifecycle.ExpiredRetention",
        "true",
        r#"status == Lifecycle.ExpiredRetention and path == "invoices/only-one.pdf""#,
    ] {
        let source = format!(
            r#"
exceptions acme_billing {{
  except multi_tenant.no_physical_delete
    for storage.BucketObject where prefix == "invoices/"
    when {guard}
    because "Limit the purge permission"
}}
"#
        );
        let file = parse_file("exceptions.siv", &source).unwrap();
        let Declaration::Exceptions(exceptions) = &file.declarations[0] else {
            panic!("expected exceptions");
        };
        project.exceptions = Some(exceptions.clone());
        let model = golden_model(&project);
        let report = analyze_model(&model, VerificationLevel::L1, &cfg).unwrap();
        assert!(!report.has_errors(), "{guard}: {report:?}");
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::GlobalUnsat),
            "{guard}: {report:?}"
        );
        assert_eq!(report.exceptions_checked, 1);
        assert_eq!(model.exceptions.len(), 1);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::DeadAntecedent
                    && f.subject.contains("invoice_pdfs")
                    && f.severity == FindingSeverity::Fail),
            "{guard}: {report:?}"
        );
        assert!(
            analyze_runtime_l1(&model, &cfg, None)
                .unwrap()
                .has_failures(false)
        );
        assert_expired_invoices(&model, &cfg, [false, false]);
    }
}

#[test]
fn can_exist_blocks_inverted_timeouts_and_allows_valid_chain() {
    if !require_z3() {
        return;
    }
    let model = golden_model(&golden_project());
    let cfg = SolverConfig {
        scope: 4,
        ..Default::default()
    };

    let bad_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../../examples/golden-set/packages/timeout-chain/l2/scenarios/inverted_timeouts.siv",
    );
    let bad_src = std::fs::read_to_string(&bad_path).unwrap();
    let bad_file = parse_file("inverted.siv", &bad_src).unwrap();
    let Declaration::Scenario(bad_sc) = &bad_file.declarations[0] else {
        panic!("expected scenario");
    };

    let res = check_can_exist(&model, bad_sc, &cfg).unwrap();
    assert!(!res.can_exist);
    assert!(
        res.blocking_core
            .iter()
            .any(|c| c == "rule:timeout_chain.ordered"),
        "blocking core should name timeout_chain.ordered: {:?}",
        res.blocking_core
    );

    let good_src = r#"
scenario valid_timeouts on ServiceBoundary expect pass {
  Worker w { name: "billing", timeout_ms: 1000 }
  Gateway g { name: "gw", timeout_ms: 3000 }
  Ingress i { name: "edge", timeout_ms: 10000 }
  g.fronts(w)
  i.exposes(g)
}
"#;
    let good_file = parse_file("valid.siv", good_src).unwrap();
    let Declaration::Scenario(good_sc) = &good_file.declarations[0] else {
        panic!("expected scenario");
    };
    let res_good = check_can_exist(&model, good_sc, &cfg).unwrap();
    assert!(res_good.can_exist);
}

#[test]
fn detects_redundant_rule_and_synthesizes_diverse_models() {
    if !require_z3() {
        return;
    }
    let src = r#"
metamodel Net {
  entity Service { timeout_ms: Int }
}
rule net.min_timeout_100 on Net {
  summary "Timeout must be > 100"
  docs "d1.md"
  invariant {
    for s: Service
    assert s.timeout_ms > 100
  }
}
rule net.min_timeout_50 on Net {
  summary "Timeout must be > 50 (implied by > 100)"
  docs "d2.md"
  invariant {
    for s: Service
    assert s.timeout_ms > 50
  }
}
"#;
    let file = parse_file("red.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };

    // A different rule is negated in each frame. Neither its assertion nor
    // the generated formula name should appear in its own redundancy core.
    let mut reversed = merged.clone();
    reversed.rules.reverse();
    for model in [&merged, &reversed] {
        let report = analyze_model(model, VerificationLevel::L0, &cfg).unwrap();
        assert!(!report.has_failures(false));
        assert!(report.has_failures(true));
        let redundant: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.kind == FindingKind::RedundantRule)
            .collect();
        assert_eq!(redundant.len(), 1, "{report:#?}");
        assert_eq!(redundant[0].subject, "net.min_timeout_50");
        let core = &redundant[0].unsat_core;
        assert!(
            core.iter().any(|s| s == "rule:net.min_timeout_100"),
            "{report:#?}"
        );
        assert!(
            core.iter()
                .all(|s| !s.contains("siv_sweep_") && s != "rule:net.min_timeout_50")
        );
    }

    let mut probes = Vec::new();
    let runtime = analyze_runtime_l1(&merged, &cfg, Some(&mut probes)).unwrap();
    assert_eq!(runtime.rules_checked, 2);
    assert!(runtime.findings.is_empty(), "{runtime:?}");
    assert!(probes.iter().any(|p| p.kind == "global"));
    assert!(probes.iter().all(|p| p.kind != "redundancy"));

    let models = synthesize_models(&merged, 3, false, &cfg).unwrap();
    assert_eq!(models.len(), 3);
    assert_ne!(models[0].assignments, models[1].assignments);
}

#[test]
fn handles_graph_acyclic_and_reaches_avoiding() {
    if !require_z3() {
        return;
    }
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
  docs "d.md"
  invariant {
    assert acyclic(calls)
  }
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
    let file = parse_file("graph.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };

    let report = analyze_model(&merged, VerificationLevel::L0, &cfg).unwrap();
    assert!(!report.has_failures(false));

    // A 2-node cycle should be blocked by `acyclic(calls)`
    let cyc_src = r#"
scenario two_cycle on Sys expect fail {
  Node a { name: "a" }
  Node b { name: "b" }
  a.calls(b)
  b.calls(a)
}
"#;
    let cyc_file = parse_file("cyc.siv", cyc_src).unwrap();
    let Declaration::Scenario(cyc_sc): &Declaration = &cyc_file.declarations[0] else {
        panic!("expected scenario");
    };
    let res = check_can_exist(&merged, cyc_sc, &cfg).unwrap();
    assert!(!res.can_exist);
    assert!(res.blocking_core.iter().any(|c| c == "rule:sys.no_cycles"));
}

#[test]
fn missing_solver_binary_returns_solver_unavailable() {
    let src = r#"
metamodel M { entity X { v: Int } }
rule m.pos on M {
  summary "pos"
  docs "d.md"
  invariant { for x: X assert x.v > 0 }
}
"#;
    let file = parse_file("m.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    let cfg = SolverConfig {
        binary: "definitely_nonexistent_z3_binary_12345".to_string(),
        scope: 2,
        timeout_ms: 1000,
    };
    let err = analyze_model(&merged, VerificationLevel::L0, &cfg).unwrap_err();
    assert!(matches!(err, SolverError::SolverUnavailable { .. }));
}

#[test]
fn contradictory_unconditional_rules_fail_l0_non_vacuity() {
    if !require_z3() {
        return;
    }
    let src = r#"
metamodel M {
  entity S { n: Int }
}
rule m.gt on M {
  summary "s.n > 5"
  docs "d1.md"
  invariant {
    for s: S
    assert s.n > 5
  }
}
rule m.lt on M {
  summary "s.n < 3"
  docs "d2.md"
  invariant {
    for s: S
    assert s.n < 3
  }
}
"#;
    let file = parse_file("contra.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let merged = merge_l0_package(&env, &[file]).unwrap();
    let cfg = SolverConfig {
        scope: 4,
        ..Default::default()
    };

    let report = analyze_model(&merged, VerificationLevel::L0, &cfg).unwrap();
    assert!(
        report.has_failures(false),
        "contradictory unconditional rules must fail L0, got: {report:#?}"
    );
    let finding = report
        .findings
        .iter()
        .find(|f| f.kind == FindingKind::VacuousType && f.subject == "M.S")
        .expect("should report VacuousType failure for M.S");
    assert_eq!(finding.severity, FindingSeverity::Fail);
    assert!(
        finding.unsat_core.iter().any(|c| c == "rule:m.gt")
            && finding.unsat_core.iter().any(|c| c == "rule:m.lt"),
        "unsat core must name both contradicting rules: {:?}",
        finding.unsat_core
    );
}

#[test]
fn solver_unknown_produces_inconclusive_in_analyze_and_can_exist() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("siv_mock_unknown_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let mock_z3 = tmp.join("mock_z3.sh");
        std::fs::write(
            &mock_z3,
            "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *'(check-sat)'*) echo unknown ;;\n    *'(exit)'*) exit 0 ;;\n  esac\ndone\n",
        )
        .unwrap();
        std::fs::set_permissions(&mock_z3, std::fs::Permissions::from_mode(0o755)).unwrap();

        let src = r#"
metamodel M { entity S { n: Int } }
rule m.pos on M {
  summary "pos"
  docs "d.md"
  invariant { for s: S assert s.n > 0 }
}
scenario sc on M expect pass {
  S s { n: 1 }
}
"#;
        let file = parse_file("unk.siv", src).unwrap();
        let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
        let merged = merge_l0_package(&env, std::slice::from_ref(&file)).unwrap();
        let cfg = SolverConfig {
            binary: mock_z3.to_string_lossy().into_owned(),
            scope: 2,
            timeout_ms: 1000,
        };

        let report = analyze_model(&merged, VerificationLevel::L0, &cfg).unwrap();
        assert!(report.has_errors(), "unknown must set has_errors()");
        assert!(report.has_failures(false), "unknown must fail closed");
        assert!(
            report.findings.iter().any(
                |f| f.kind == FindingKind::Inconclusive && f.severity == FindingSeverity::Error
            ),
            "expected Inconclusive finding, got: {report:#?}"
        );

        let Declaration::Scenario(sc) = &file.declarations[2] else {
            panic!("expected scenario");
        };
        let ce = check_can_exist(&merged, sc, &cfg).unwrap();
        assert!(ce.inconclusive, "can-exist must flag inconclusive=true");
        assert!(!ce.can_exist);

        // synthesize_models must also fail closed with SolverError::Inconclusive (never silent empty list)
        let synth_err = synthesize_models(&merged, 3, false, &cfg)
            .expect_err("synthesize_models must error on solver unknown");
        assert!(
            matches!(synth_err, SolverError::Inconclusive { .. }),
            "expected SolverError::Inconclusive, got: {synth_err:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[test]
fn exception_matches_filter_structurally_across_files_and_supports_named_binding() {
    let mm_src = r#"
metamodel DataModel {
  entity Record { name: String }
  entity Operation { name: String }
  subset DataRecord of Record
  relation Operation.deletes(DataRecord)
}
rule data.no_delete on DataModel {
  summary "No deletes"
  docs "d.md"
  invariant {
    for op: Operation, rec: DataRecord
    forbid op.deletes(rec)
  }
}
"#;
    let binder_src = r#"
binder app {
  bind app_logs: storage.BucketObject where prefix == "logs/" as DataModel.DataRecord
  bind invoice_pdfs: storage.BucketObject where prefix == "invoices/" as DataModel.DataRecord
}
"#;
    let exc_filter_src = r#"
exceptions app {
  except data.no_delete
    for storage.BucketObject where prefix == "invoices/"
    because "Retention purge"
}
"#;
    let exc_named_src = r#"
exceptions app {
  except data.no_delete
    for invoice_pdfs
    because "Named binding exemption"
}
"#;
    let exc_mismatch_src = r#"
exceptions app {
  except data.no_delete
    for storage.BucketObject where prefix == "archive/"
    because "Should not fall back to app_logs"
}
"#;

    let mm_file = parse_file("mm.siv", mm_src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&mm_file)).unwrap();
    let Declaration::Rule(rule) = &mm_file.declarations[1] else {
        panic!("expected rule");
    };

    let binder_file = parse_file("binder.siv", binder_src).unwrap();
    let Declaration::Binder(bdecl) = &binder_file.declarations[0] else {
        panic!("expected binder");
    };
    let resolved_binder = siv_ir::ir::ResolvedBinder {
        name: bdecl.name.clone(),
        bindings: bdecl
            .items
            .iter()
            .filter_map(|it| match it {
                siv_ir::ast::BinderItem::Bind(b) => Some(siv_ir::ir::ResolvedBinding {
                    qualified_name: b.label.as_ref().map(|l| format!("app.{l}")),
                    source_type: b.source_type.as_dotted(),
                    filter: b.filter.clone(),
                    targets: b.targets.iter().map(|t| t.as_dotted()).collect(),
                    exclusions: vec![],
                    defined_in: b.span.clone(),
                }),
                _ => None,
            })
            .collect(),
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };

    // 1. Structural filter match across different file picks `app.invoice_pdfs`, NOT `app.app_logs`
    let f1 = parse_file("exceptions_other_file.siv", exc_filter_src).unwrap();
    let Declaration::Exceptions(e1) = &f1.declarations[0] else {
        panic!("expected exceptions");
    };
    let m1 = merge_l1_project(
        &env,
        std::slice::from_ref(rule),
        &[],
        None,
        &resolved_binder,
        Some(e1),
    )
    .expect("cross-file identical filter must match invoice_pdfs");
    assert_eq!(m1.exceptions.len(), 1);
    assert_eq!(m1.exceptions[0].bound_class_id, "app.invoice_pdfs");

    // 2. Named binding target (`for invoice_pdfs`) resolves directly
    let f2 = parse_file("exceptions_named.siv", exc_named_src).unwrap();
    let Declaration::Exceptions(e2) = &f2.declarations[0] else {
        panic!("expected exceptions");
    };
    let m2 = merge_l1_project(
        &env,
        std::slice::from_ref(rule),
        &[],
        None,
        &resolved_binder,
        Some(e2),
    )
    .expect("named binding exception must resolve");
    assert_eq!(m2.exceptions[0].bound_class_id, "app.invoice_pdfs");

    // 3. Mismatched filter must error instead of silently falling back to `app.app_logs`
    let f3 = parse_file("exceptions_bad.siv", exc_mismatch_src).unwrap();
    let Declaration::Exceptions(e3) = &f3.declarations[0] else {
        panic!("expected exceptions");
    };
    let err = merge_l1_project(
        &env,
        std::slice::from_ref(rule),
        &[],
        None,
        &resolved_binder,
        Some(e3),
    )
    .expect_err("unmatched exception filter must fail instead of falling back");
    assert!(
        err.to_string().contains("does not match any bound class")
            && err.to_string().contains("exceptions_bad.siv:"),
        "expected file:line span in merge error, got: {err}"
    );

    // 4. Unnamed synthetic `bind_0_*` ID must NOT be user-addressable in exceptions
    let unnamed_binder = siv_ir::ir::ResolvedBinder {
        name: "app".into(),
        bindings: vec![siv_ir::ir::ResolvedBinding {
            qualified_name: None,
            source_type: "storage.BucketObject".into(),
            filter: None,
            targets: vec!["DataModel.DataRecord".into()],
            exclusions: vec![],
            defined_in: siv_ir::Span::new("binder.siv", 1, 1, 0, 0),
        }],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };
    let synth_id_exc = parse_file(
        "exc_synth.siv",
        r#"
exceptions app {
  except data.no_delete
    for bind_0_storage.BucketObject
    because "Must not match synthetic internal ID"
}
"#,
    )
    .unwrap();
    let Declaration::Exceptions(e_synth) = &synth_id_exc.declarations[0] else {
        panic!("expected exceptions");
    };
    assert!(
        merge_l1_project(
            &env,
            std::slice::from_ref(rule),
            &[],
            None,
            &unnamed_binder,
            Some(e_synth),
        )
        .is_err(),
        "synthetic bind_0_* ID must not be addressable in exceptions"
    );
}

#[test]
fn runtime_waivers_never_change_analysis_or_scenario_witnesses() {
    if !require_z3() {
        return;
    }
    let mm_src = r#"
metamodel M {
  entity Svc { timeout_ms: Int }
}
rule m.min_timeout on M {
  summary "Timeout must be >= 1000"
  docs "d.md"
  invariant {
    for s: Svc
    assert s.timeout_ms >= 1000
  }
}
"#;
    let mm_file = parse_file("mm.siv", mm_src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&mm_file)).unwrap();
    let Declaration::Rule(rule) = &mm_file.declarations[1] else {
        panic!("expected rule");
    };
    let resolved_binder = siv_ir::ir::ResolvedBinder {
        name: "app".into(),
        bindings: vec![siv_ir::ir::ResolvedBinding {
            qualified_name: Some("app.legacy_svcs".into()),
            source_type: "k8s.Service".into(),
            filter: None,
            targets: vec!["M.Svc".into()],
            exclusions: vec![],
            defined_in: siv_ir::Span::new("binder.siv", 1, 1, 0, 0),
        }],
        relation_bindings: vec![],
        unclassified_policies: vec![],
    };

    // 1. Valid data-waiver exception: must PASS cleanly even with --strict (no noisy warning)
    let ok_exc_src = r#"
exceptions app {
  except m.min_timeout
    for legacy_svcs
    when timeout_ms == 500
    because "Legacy webhook service waiver"
}
"#;
    let f_ok = parse_file("ok_exc.siv", ok_exc_src).unwrap();
    let Declaration::Exceptions(e_ok) = &f_ok.declarations[0] else {
        panic!("expected exceptions");
    };
    let m_ok = merge_l1_project(
        &env,
        std::slice::from_ref(rule),
        &[],
        None,
        &resolved_binder,
        Some(e_ok),
    )
    .unwrap();
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let rep_ok = analyze_model(&m_ok, VerificationLevel::L1, &cfg).unwrap();
    assert!(
        !rep_ok.has_failures(true),
        "data-waiver exception must pass --strict cleanly, got: {rep_ok:#?}"
    );

    let scenario = parse_file(
        "scenario.siv",
        r#"scenario legacy on M expect pass {
      Svc webhook { timeout_ms: 500 }
    }"#,
    )
    .unwrap();
    let Declaration::Scenario(scenario) = &scenario.declarations[0] else {
        panic!("expected scenario")
    };
    let result = check_can_exist(&m_ok, scenario, &cfg).unwrap();
    assert!(!result.can_exist && !result.inconclusive, "{result:?}");

    // A well-typed, impossible guard is reported by runtime usage checks only.
    let dead_exc_src = r#"
exceptions app {
  except m.min_timeout
    for legacy_svcs
    when timeout_ms < 0 and timeout_ms > 10
    because "Impossible condition"
}
"#;
    let f_dead = parse_file("dead_exc.siv", dead_exc_src).unwrap();
    let Declaration::Exceptions(e_dead) = &f_dead.declarations[0] else {
        panic!("expected exceptions");
    };
    let m_dead = merge_l1_project(
        &env,
        std::slice::from_ref(rule),
        &[],
        None,
        &resolved_binder,
        Some(e_dead),
    )
    .unwrap();
    let rep_dead = analyze_model(&m_dead, VerificationLevel::L1, &cfg).unwrap();
    assert_eq!(rep_dead.findings, rep_ok.findings);
    assert_eq!(rep_dead.exceptions_checked, 1);

    // 3. `implies` in a `when` guard: bare fields are qualified on both sides by the merger.
    let implies_exc = |when: &str| {
        let src = format!(
            "exceptions app {{\n  except m.min_timeout\n    for legacy_svcs\n    when {when}\n    because \"x\"\n}}\n"
        );
        let f = parse_file("implies_exc.siv", &src).unwrap();
        let Declaration::Exceptions(e) = &f.declarations[0] else {
            panic!("expected exceptions");
        };
        let m = merge_l1_project(
            &env,
            std::slice::from_ref(rule),
            &[],
            None,
            &resolved_binder,
            Some(e),
        )
        .expect("exception guard with `implies` must merge");
        analyze_model(&m, VerificationLevel::L1, &cfg).unwrap()
    };
    let live = implies_exc("timeout_ms > 10 implies timeout_ms == 500");
    let dead = implies_exc("timeout_ms > 10 and (timeout_ms > 10 implies timeout_ms < 0)");
    assert_eq!(live.findings, rep_ok.findings);
    assert_eq!(dead.findings, rep_ok.findings);
}

#[test]
fn legitimate_single_rule_prohibitions_pass_l0_while_self_contradictory_guard_fails() {
    if !require_z3() {
        return;
    }
    // 1. Both unguarded (`for c: LegacyCall`) and guarded (`for c: Call when c.raw`)
    //    are legitimate single-rule prohibitions and must PASS L0.
    let legit_src = r#"
metamodel M {
  entity Call { raw: Bool }
  subset LegacyCall of Call
}
prohibition rule m.no_legacy on M {
  summary "No legacy calls"
  docs "d1.md"
  invariant {
    for c: LegacyCall
  }
}
prohibition rule m.no_raw on M {
  summary "No raw calls"
  docs "d2.md"
  invariant {
    for c: Call
    when c.raw == true
  }
}
"#;
    let f_legit = parse_file("legit_prohibit.siv", legit_src).unwrap();
    let env_legit = typecheck_files(std::slice::from_ref(&f_legit)).unwrap();
    let m_legit = merge_l0_package(&env_legit, &[f_legit]).unwrap();
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let rep_legit = analyze_model(&m_legit, VerificationLevel::L0, &cfg).unwrap();
    assert!(
        !rep_legit.has_failures(false),
        "legitimate single-rule prohibitions must not fail L0: {rep_legit:#?}"
    );

    // 2. A self-contradictory `when` guard (`n > 5 and n < 3`) has an empty unsat core and MUST FAIL.
    let bad_guard_src = r#"
metamodel M {
  entity Item { n: Int }
}
rule m.bad_guard on M {
  summary "Impossible guard"
  docs "d.md"
  invariant {
    for i: Item
    when i.n > 5 and i.n < 3
    assert i.n == 0
  }
}
"#;
    let f_bad = parse_file("bad_guard.siv", bad_guard_src).unwrap();
    let env_bad = typecheck_files(std::slice::from_ref(&f_bad)).unwrap();
    let m_bad = merge_l0_package(&env_bad, &[f_bad]).unwrap();
    let rep_bad = analyze_model(&m_bad, VerificationLevel::L0, &cfg).unwrap();
    assert!(
        rep_bad.has_failures(false),
        "self-contradictory when-guard must fail L0: {rep_bad:#?}"
    );
    let dead_guard = rep_bad
        .findings
        .iter()
        .find(|f| f.kind == FindingKind::DeadAntecedent)
        .expect("expected DeadAntecedent for self-contradictory guard");
    assert!(dead_guard.unsat_core.is_empty());
    assert!(dead_guard.message.contains("Self-contradictory"));
}

#[test]
fn optional_fields_and_has_follow_strict_bivalued_semantics_in_z3() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };

    let mm = r#"
metamodel M {
  entity T { x?: Int }
  entity C { y: Int }
}
"#;
    let absent_scenario_src = r#"
scenario absent on M expect pass {
  T t1 {}
  C c1 { y: 10 }
}
"#;
    let sc_file = parse_file("absent.siv", absent_scenario_src).unwrap();
    let Declaration::Scenario(absent_sc) = &sc_file.declarations[0] else {
        panic!("expected scenario");
    };

    // 6-case NULL/optional bivalued matrix verified against Z3 when `t1.x` is absent
    let cases = [
        ("for t: T assert has(t.x) and t.x > 0", false),
        ("for t: T assert has(t.x) and t.x != 0", false),
        ("for t: T assert not (has(t.x) and t.x == 0)", true),
        ("for t: T forbid has(t.x) and t.x <= 0", true),
        (
            "for t: T assert forall c: C where (has(t.x) and t.x < c.y)",
            false,
        ),
        ("assert forall t: T where (has(t.x) and t.x > 0)", false),
    ];

    for (inv_body, expected_can_exist) in cases {
        let src = format!(
            "{mm}\nrule m.r on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ {inv_body} }}\n}}\n"
        );
        let file = parse_file("case.siv", &src).unwrap();
        let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
        let model = merge_l0_package(&env, &[file]).unwrap();
        let res = check_can_exist(&model, absent_sc, &cfg).unwrap();
        assert_eq!(
            res.can_exist, expected_can_exist,
            "Z3 mismatch for `{inv_body}` with absent optional field: {res:#?}"
        );
    }

    // `when has(t.x) assert t.x > 0` allows absent x and positive x, blocks non-positive x
    let guarded_src = format!(
        "{mm}\nrule m.pos_if_set on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{\n    for t: T\n    when has(t.x)\n    assert t.x > 0\n  }}\n}}\n"
    );
    let gf = parse_file("guarded.siv", &guarded_src).unwrap();
    let genv = typecheck_files(std::slice::from_ref(&gf)).unwrap();
    let gmodel = merge_l0_package(&genv, &[gf]).unwrap();

    assert!(check_can_exist(&gmodel, absent_sc, &cfg).unwrap().can_exist);

    let pos_sc_f =
        parse_file("pos.siv", "scenario pos on M expect pass { T t1 { x: 5 } }").unwrap();
    let Declaration::Scenario(pos_sc) = &pos_sc_f.declarations[0] else {
        unreachable!();
    };
    assert!(check_can_exist(&gmodel, pos_sc, &cfg).unwrap().can_exist);

    let neg_sc_f = parse_file(
        "neg.siv",
        "scenario neg on M expect fail { T t1 { x: -1 } }",
    )
    .unwrap();
    let Declaration::Scenario(neg_sc) = &neg_sc_f.declarations[0] else {
        unreachable!();
    };
    assert!(!check_can_exist(&gmodel, neg_sc, &cfg).unwrap().can_exist);

    // `has(t.x) == false` must lower and evaluate cleanly in Z3
    let eq_false_src = format!(
        "{mm}\nrule m.must_omit on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ for t: T assert has(t.x) == false }}\n}}\n"
    );
    let ef = parse_file("eq_false.siv", &eq_false_src).unwrap();
    let eenv = typecheck_files(std::slice::from_ref(&ef)).unwrap();
    let emodel = merge_l0_package(&eenv, &[ef]).unwrap();
    assert!(check_can_exist(&emodel, absent_sc, &cfg).unwrap().can_exist);
    assert!(!check_can_exist(&emodel, pos_sc, &cfg).unwrap().can_exist);

    // Standalone `--can-exist` scenario missing a required field (`C.y`) MUST fail typecheck
    let bad_req_sc_f = parse_file(
        "bad_req.siv",
        "scenario missing_y on M expect pass { C c1 {} }",
    )
    .unwrap();
    let Declaration::Scenario(bad_req_sc) = &bad_req_sc_f.declarations[0] else {
        unreachable!();
    };
    let err = check_can_exist(&emodel, bad_req_sc, &cfg)
        .expect_err("scenario missing required field must be rejected by check_can_exist");
    assert!(err.to_string().contains("missing required field 'y'"));
}

// ---------------------------------------------------------------------------------------------
// Model synthesis (ADR-007 Tier 2): non-vacuous positive worlds, blocking on the observable
// projection only.
// ---------------------------------------------------------------------------------------------

const SYNTH_SRC: &str = r#"
metamodel Net {
  entity Worker { t: Int }
  entity Gateway { t: Int }
  relation Gateway.fronts(Worker)
}
rule net.ordered on Net {
  summary "worker timeout below gateway timeout"
  docs "d.md"
  invariant {
    for w: Worker, g: Gateway
    when g.fronts(w)
    assert w.t < g.t
  }
}
"#;

fn synth_model(src: &str) -> siv_solver::MergedModel {
    let file = parse_file("synth.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    merge_l0_package(&env, &[file]).unwrap()
}

/// What a Back-end can observe of a decoded model, computed independently of the production
/// blocking clause: live `(type, slot)` pairs, relation tuples between live slots, and the
/// attributes of live slots.
fn observable_projection(
    model: &siv_solver::MergedModel,
    scope: usize,
    synth: &siv_solver::SynthesisModel,
) -> std::collections::BTreeSet<String> {
    use siv_solver::smt::{attr_sym, in_sym, rel_sym};
    let is_true = |s: &str| synth.assignments.get(s).map(String::as_str) == Some("true");
    let mut obs = std::collections::BTreeSet::new();
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for slot in 0..scope {
                if !is_true(&in_sym(&ent.canonical, slot)) {
                    continue;
                }
                obs.insert(format!("live {} {slot}", ent.canonical));
                for fname in ent.fields.keys() {
                    let v = synth
                        .assignments
                        .get(&attr_sym(&ent.canonical, fname, slot));
                    obs.insert(format!("attr {} {slot} {fname}={v:?}", ent.canonical));
                }
            }
        }
        for rel in &mm.relations {
            for a in 0..scope {
                for b in 0..scope {
                    if is_true(&rel_sym(&rel.canonical, &[a, b]))
                        && is_true(&in_sym(&rel.receiver, a))
                        && is_true(&in_sym(&rel.params[0], b))
                    {
                        obs.insert(format!("rel {} {a} {b}", rel.canonical));
                    }
                }
            }
        }
    }
    obs
}

#[test]
fn positive_models_exercise_the_when_guard_and_are_observably_distinct() {
    if !require_z3() {
        return;
    }
    let merged = synth_model(SYNTH_SRC);
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let models = synthesize_models(&merged, 6, false, &cfg).unwrap();
    assert_eq!(models.len(), 6, "enough distinct worlds exist at scope 3");

    let rel = "Net.Gateway.fronts";
    for (i, m) in models.iter().enumerate() {
        let obs = observable_projection(&merged, cfg.scope, m);
        // `exists w: Worker, g: Gateway. g.fronts(w)`: the guard holds at least once
        assert!(
            obs.iter().any(|o| o.starts_with(&format!("rel {rel} "))),
            "positive world #{i} never exercises the `when` guard: {obs:#?}"
        );
    }

    let projections: std::collections::BTreeSet<_> = models
        .iter()
        .map(|m| observable_projection(&merged, cfg.scope, m))
        .collect();
    assert_eq!(
        projections.len(),
        models.len(),
        "worlds must differ in what is observable, not only in constants of non-live slots"
    );
}

#[test]
fn positive_models_of_a_rule_without_guard_contain_a_tuple_of_the_for_domain() {
    if !require_z3() {
        return;
    }
    let merged = synth_model(
        r#"
metamodel M { entity Item { v: Int } entity Other { v: Int } }
rule m.positive on M {
  summary "v positive"
  docs "d.md"
  invariant {
    for i: Item
    assert i.v > 0
  }
}
"#,
    );
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let models = synthesize_models(&merged, 5, false, &cfg).unwrap();
    assert!(!models.is_empty());
    for m in &models {
        let obs = observable_projection(&merged, cfg.scope, m);
        assert!(
            obs.iter().any(|o| o.starts_with("live M.Item ")),
            "an `Item` (the rule's `for` domain) must exist: {obs:#?}"
        );
    }
}

#[test]
fn positive_models_of_a_global_rule_contain_a_tuple_of_its_quantified_domain() {
    if !require_z3() {
        return;
    }
    // `assert acyclic(r)` has no `for`: it desugars to `forall x: Node. ...`. A world without any
    // `Node` (only an `Other`) satisfies it vacuously, and the SQL oracle counts zero evaluated
    // entities for it, so such a world must not be offered as a positive one. Boolean attributes
    // and scope 2 keep the worlds few enough that asking for 40 enumerates all of them.
    let merged = synth_model(
        r#"
metamodel M {
  entity Node { b: Bool }
  entity Other { b: Bool }
  relation Node.next(Node)
}
rule m.acyclic on M {
  summary "next is acyclic"
  docs "d.md"
  invariant {
    assert acyclic(next)
  }
}
"#,
    );
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let models = synthesize_models(&merged, 40, false, &cfg).unwrap();
    assert!(!models.is_empty());
    for m in &models {
        let obs = observable_projection(&merged, cfg.scope, m);
        assert!(
            obs.iter().any(|o| o.starts_with("live M.Node ")),
            "a `Node` (the domain the global rule quantifies over) must exist: {obs:#?}"
        );
    }
}

#[test]
fn positive_models_are_empty_when_the_guard_can_never_hold() {
    if !require_z3() {
        return;
    }
    let merged = synth_model(
        r#"
metamodel M { entity Item { v: Int } }
rule m.dead on M {
  summary "dead guard"
  docs "d.md"
  invariant {
    for i: Item
    when i.v > 5 and i.v < 3
    assert i.v > 0
  }
}
"#,
    );
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    // No positive world can exercise the guard: none is invented (L0 reports the dead guard).
    assert!(
        synthesize_models(&merged, 3, false, &cfg)
            .unwrap()
            .is_empty()
    );
    // With a dead guard the rule can never be violated either, so there is no counter-model.
    assert!(
        synthesize_models(&merged, 3, true, &cfg)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn negative_models_are_observably_distinct() {
    if !require_z3() {
        return;
    }
    let merged = synth_model(SYNTH_SRC);
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let models = synthesize_models(&merged, 6, true, &cfg).unwrap();
    assert_eq!(models.len(), 6);
    let projections: std::collections::BTreeSet<_> = models
        .iter()
        .map(|m| observable_projection(&merged, cfg.scope, m))
        .collect();
    assert_eq!(projections.len(), models.len());
}

// ---------------------------------------------------------------------------------------------
// Integer semantics: every `Int` attribute is bounded to i64 (docs/spec/siv-language.md, "Integer
// semantics"); intermediate arithmetic stays mathematical.
// ---------------------------------------------------------------------------------------------

#[test]
fn int_attributes_are_bounded_to_i64_in_the_encoding() {
    let src = "metamodel M {\n  entity T {\n    f?: Int\n    g: Int\n  }\n}\n";
    let file = parse_file("m.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let model = merge_l0_package(&env, &[file]).unwrap();
    let mut enc = siv_solver::smt::SmtEncoder::new(&model, 1);
    let prelude = enc.emit_prelude().unwrap();
    for field in ["f", "g"] {
        let sym = siv_solver::smt::attr_sym("M.T", field, 0);
        let axiom = format!(
            "(assert (and (>= {sym} (- 9223372036854775808)) (<= {sym} 9223372036854775807)))"
        );
        assert!(prelude.contains(&axiom), "missing `{axiom}` in:\n{prelude}");
    }
}

#[test]
fn can_exist_cannot_synthesize_an_int_attribute_outside_i64() {
    if !require_z3() {
        return;
    }
    // One named `T` plus one free slot for the witness.
    let sc_file = parse_file("sc.siv", "scenario s on M expect pass { T t1 { g: 0 } }").unwrap();
    let Declaration::Scenario(sc) = &sc_file.declarations[0] else {
        unreachable!();
    };
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let can_exist = |inv: &str| {
        let src = format!(
            "metamodel M {{\n  entity T {{\n    g: Int\n  }}\n}}\nrule m.r on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ {inv} }}\n}}\n"
        );
        let file = parse_file("case.siv", &src).unwrap();
        let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
        let model = merge_l0_package(&env, &[file]).unwrap();
        let res = check_can_exist(&model, sc, &cfg).unwrap();
        assert!(!res.inconclusive, "{inv}");
        res.can_exist
    };
    // Outside i64: no such attribute value can exist, so the rule cannot be satisfied.
    assert!(!can_exist(
        "assert exists t: T where t.g > 9223372036854775807"
    ));
    // Below i64::MIN (the literal itself cannot be lexed): `g + 2 < MIN + 1` needs g <= MIN - 2.
    assert!(!can_exist(
        "assert exists t: T where t.g + 2 < -9223372036854775807"
    ));
    // The bounds themselves are attainable.
    assert!(can_exist(
        "assert exists t: T where t.g == 9223372036854775807"
    ));
    assert!(can_exist(
        "assert exists t: T where t.g == -9223372036854775807"
    ));
    // i64::MIN itself (`g + 1 == MIN + 1`).
    assert!(can_exist(
        "assert exists t: T where t.g + 1 == -9223372036854775807"
    ));
    // Intermediate arithmetic is still mathematical: `g + 1` may exceed i64::MAX (the runner
    // answers ERROR for such a world; the solver does not invent a wrong PASS/FAIL).
    assert!(can_exist(
        "assert exists t: T where t.g + 1 > 9223372036854775807"
    ));
}

fn binder_from_decl(decl: &siv_ir::ast::BinderDecl) -> siv_ir::ir::ResolvedBinder {
    let mut bindings = Vec::new();
    let mut relation_bindings = Vec::new();
    for item in &decl.items {
        match item {
            siv_ir::ast::BinderItem::Bind(b) => bindings.push(siv_ir::ir::ResolvedBinding {
                qualified_name: b.label.as_ref().map(|l| format!("{}.{l}", decl.name)),
                source_type: b.source_type.as_dotted(),
                filter: b.filter.clone(),
                targets: b.targets.iter().map(|t| t.as_dotted()).collect(),
                exclusions: Vec::new(),
                defined_in: b.span.clone(),
            }),
            siv_ir::ast::BinderItem::BindRelation(br) => {
                relation_bindings.push(siv_ir::ir::ResolvedRelationBinding {
                    source_relation: br.source_relation.as_dotted(),
                    targets: br.targets.iter().map(|t| t.as_dotted()).collect(),
                    defined_in: br.span.clone(),
                });
            }
            _ => {}
        }
    }
    siv_ir::ir::ResolvedBinder {
        name: decl.name.clone(),
        bindings,
        relation_bindings,
        unclassified_policies: Vec::new(),
    }
}

#[test]
fn multi_target_exception_guard_is_lowered_without_solver_probes() {
    if !require_z3() {
        return;
    }
    let build = |targets: &str, extra_rule: &str| {
        let src = format!(
            r#"
metamodel M1 {{
  entity A {{ a_flag: Bool  opt_a?: Int }}
}}
metamodel M2 {{
  entity B {{ b_flag: Bool  opt_b?: Int }}
}}
rule m.r on M1 {{
  summary "s"
  docs "d.md"
  invariant {{ for a: A assert a.a_flag == false }}
}}
{extra_rule}
binder b {{
  bind x: src.X as {targets}
}}
exceptions ex {{
  except m.r for x when a.a_flag == true and a.b_flag == true and has(a.opt_a) and has(a.opt_b) and exists y: A where (a.b_flag == true and y.a_flag == false) because "mixed targets"
}}
"#
        );
        let file = parse_file("multi_exc.siv", &src).unwrap();
        let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
        let rules: Vec<RuleDecl> = file
            .declarations
            .iter()
            .filter_map(|d| match d {
                Declaration::Rule(r) => Some(r.clone()),
                _ => None,
            })
            .collect();
        let binder_decl = file
            .declarations
            .iter()
            .find_map(|d| match d {
                Declaration::Binder(b) => Some(b),
                _ => None,
            })
            .unwrap();
        let exc_decl = file
            .declarations
            .iter()
            .find_map(|d| match d {
                Declaration::Exceptions(e) => Some(e),
                _ => None,
            })
            .unwrap();
        let resolved = binder_from_decl(binder_decl);
        merge_l1_project(&env, &rules, &[], None, &resolved, Some(exc_decl)).unwrap()
    };

    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    for targets in ["M1.A, M2.B", "M2.B, M1.A"] {
        let model = build(targets, "");
        assert!(model.exceptions[0].when_guard.is_some());
        let rep = analyze_model(&model, VerificationLevel::L1, &cfg).unwrap();
        assert!(
            !rep.has_failures(false),
            "multi-target exception guard must pass L1 for '{targets}': {rep:#?}"
        );

        // Even when the guard is unreachable, the obligation is unchanged.
        let kill_opt_b = r#"
rule m.no_opt_b on M2 {
  summary "s"
  docs "d.md"
  invariant { for b: B assert not has(b.opt_b) }
}
"#;
        let dead_model = build(targets, kill_opt_b);
        let dead_rep = analyze_model(&dead_model, VerificationLevel::L1, &cfg).unwrap();
        assert!(dead_rep.findings.is_empty(), "{dead_rep:?}");
    }
}

#[test]
fn dead_antecedent_catches_single_rule_self_contradiction() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let contra_src = r#"
metamodel M {
  entity Table { x: Int }
}
rule m.contra on M {
  summary "contradictory body vs guard"
  docs "d.md"
  invariant {
    for t: Table
    when t.x > 10
    assert t.x < 5
  }
}
"#;
    let f = parse_file("contra.siv", contra_src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&f)).unwrap();
    let model = merge_l0_package(&env, &[f]).unwrap();
    let rep = analyze_model(&model, VerificationLevel::L0, &cfg).unwrap();
    let finding = rep
        .findings
        .iter()
        .find(|f| f.kind == FindingKind::DeadAntecedent && f.subject == "m.contra")
        .unwrap_or_else(|| panic!("expected DeadAntecedent on m.contra: {rep:#?}"));
    assert_eq!(finding.unsat_core, vec!["rule:m.contra"]);

    // An explicit prohibition makes a narrower ordinary obligation redundant.
    let cross_forbid = r#"
metamodel M {
  entity Call { raw: Bool  x: Int }
}
prohibition rule m.no_raw on M {
  summary "s"
  docs "d.md"
  invariant { for c: Call when c.raw == true }
}
rule m.check_raw on M {
  summary "s"
  docs "d.md"
  invariant { for c: Call when c.raw == true assert c.x > 0 }
}
"#;
    let f2 = parse_file("cross_forbid.siv", cross_forbid).unwrap();
    let env2 = typecheck_files(std::slice::from_ref(&f2)).unwrap();
    let model2 = merge_l0_package(&env2, &[f2]).unwrap();
    let rep2 = analyze_model(&model2, VerificationLevel::L0, &cfg).unwrap();
    assert!(!rep2.has_failures(false), "{rep2:#?}");
    let finding2 = rep2
        .findings
        .iter()
        .find(|f| f.kind == FindingKind::RedundantRule && f.subject == "m.check_raw")
        .unwrap_or_else(|| panic!("expected redundancy on m.check_raw: {rep2:#?}"));
    assert_eq!(finding2.unsat_core, vec!["rule:m.no_raw"]);
}

#[test]
fn synthesize_models_l1_three_entity_overlap_counterexample() {
    if !require_z3() {
        return;
    }
    // 3 root entities with pairwise bound classes (AB, BC, AC) and disjointness at scope = 3.
    // Any solution puts AB, BC, AC on slots {0, 1, 2}, so at least two of A, B, C cannot form
    // prefixes from slot 0. With unsound per-root `prefix_axioms`, synthesis falsely returns empty.
    let src = r#"
metamodel M {
  entity A { id: Int }
  entity B { id: Int }
  entity C { id: Int }
  subset A_ab of A
  subset A_ac of A
  subset B_ab of B
  subset B_bc of B
  subset C_bc of C
  subset C_ac of C
}
rule m.counts on M {
  summary "s"
  docs "d.md"
  invariant {
    assert count(x: A) == 2 and count(x: A_ab) == 1 and count(x: A_ac) == 1
       and count(x: B) == 2 and count(x: B_ab) == 1 and count(x: B_bc) == 1
       and count(x: C) == 2 and count(x: C_bc) == 1 and count(x: C_ac) == 1
  }
}
rule m.disjoint_a on M {
  summary "s"
  docs "d.md"
  invariant { for x: A_ab, y: A_ac assert x != y }
}
rule m.disjoint_b on M {
  summary "s"
  docs "d.md"
  invariant { for x: B_ab, y: B_bc assert x != y }
}
rule m.disjoint_c on M {
  summary "s"
  docs "d.md"
  invariant { for x: C_bc, y: C_ac assert x != y }
}
binder b {
  bind ab: src.AB as M.A_ab, M.B_ab
  bind bc: src.BC as M.B_bc, M.C_bc
  bind ac: src.AC as M.A_ac, M.C_ac
}
"#;
    let file = parse_file("overlap.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let rules: Vec<RuleDecl> = file
        .declarations
        .iter()
        .filter_map(|d| match d {
            Declaration::Rule(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let binder_decl = file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Binder(b) => Some(b),
            _ => None,
        })
        .unwrap();
    let resolved = binder_from_decl(binder_decl);
    let model = merge_l1_project(&env, &rules, &[], None, &resolved, None).unwrap();
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let models = synthesize_models(&model, 1, false, &cfg).unwrap();
    assert_eq!(
        models.len(),
        1,
        "3-entity overlap at scope 3 must be satisfiable without unsound prefix axioms"
    );
}

#[test]
fn string_pool_allows_distinct_values_across_multiple_string_fields() {
    if !require_z3() {
        return;
    }
    let src = r#"
metamodel M {
  entity Person {
    first: String
    last: String
  }
}
rule m.two on M {
  summary "s"
  docs "d.md"
  invariant { assert count(p: Person) == 2 }
}
rule m.distinct_fields on M {
  summary "s"
  docs "d.md"
  invariant { for p: Person assert p.first != p.last }
}
rule m.distinct_people on M {
  summary "s"
  docs "d.md"
  invariant {
    for a: Person, b: Person
    when a != b
    assert a.first != b.first and a.first != b.last and a.last != b.first and a.last != b.last
  }
}
"#;
    let file = parse_file("strings.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let model = merge_l0_package(&env, &[file]).unwrap();
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let rep = analyze_model(&model, VerificationLevel::L0, &cfg).unwrap();
    assert!(
        !rep.has_failures(false),
        "4 distinct non-literal strings across 2 instances * 2 String fields must be SAT: {rep:#?}"
    );
}

#[test]
fn ambiguous_unqualified_bind_relation_is_not_swallowed_in_merger() {
    let src = r#"
metamodel M1 {
  entity Node { id: Int }
  relation Node.edge(Node)
}
metamodel M2 {
  entity Node { id: Int }
  relation Node.edge(Node)
}
metamodel M3 {
  entity Target { id: Int }
  relation Target.link(Target)
}
binder b {
  bind relation Node.edge as M3.Target.link
}
"#;
    let file = parse_file("ambig_rel.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let binder_decl = file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Binder(b) => Some(b),
            _ => None,
        })
        .unwrap();
    let resolved = binder_from_decl(binder_decl);
    let err = merge_l1_project(&env, &[], &[], None, &resolved, None)
        .expect_err("ambiguous unqualified bind relation source must fail merger");
    assert!(
        matches!(err, SolverError::MergeError(_)) && err.to_string().contains("ambiguous"),
        "expected ambiguous MergeError, got: {err}"
    );
}

#[test]
fn l2_params_validate_rule_names_param_names_and_declared_types() {
    use std::collections::BTreeMap;

    let src = r#"
metamodel M {
  entity Item { v: Int  label: String  enabled: Bool }
}
rule m.check(threshold: Int, label: String, enabled: Bool) on M {
  summary "Typed params"
  docs "d.md"
  invariant {
    for i: Item
    when i.enabled == enabled and i.label == label
    assert i.v >= threshold
  }
}
opaque rule m.heuristic on M {
  summary "Opaque rule"
  reason "heuristic"
  docs "d.md"
}
"#;
    let file = parse_file("l2_params.siv", src).unwrap();
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();

    // 1. String supplied for Int parameter must be rejected (not silently lowered to CoreLit::String).
    let mut bad_int = BTreeMap::new();
    bad_int.insert(
        "m.check".to_string(),
        BTreeMap::from([
            ("threshold".to_string(), serde_json::json!("10")),
            ("label".to_string(), serde_json::json!("ok")),
            ("enabled".to_string(), serde_json::json!(true)),
        ]),
    );
    let err = siv_solver::merge_l0_package_with_params(&env, std::slice::from_ref(&file), &bad_int)
        .expect_err("String value for Int [l2.params] parameter must be rejected");
    assert!(
        err.to_string().contains("threshold") && err.to_string().contains("Int"),
        "expected Int type mismatch mentioning 'threshold', got: {err}"
    );

    // 2. Bool supplied for String parameter must be rejected.
    let mut bad_str = BTreeMap::new();
    bad_str.insert(
        "m.check".to_string(),
        BTreeMap::from([
            ("threshold".to_string(), serde_json::json!(10)),
            ("label".to_string(), serde_json::json!(true)),
            ("enabled".to_string(), serde_json::json!(true)),
        ]),
    );
    let err = siv_solver::merge_l0_package_with_params(&env, std::slice::from_ref(&file), &bad_str)
        .expect_err("Bool value for String [l2.params] parameter must be rejected");
    assert!(
        err.to_string().contains("label") && err.to_string().contains("String"),
        "expected String type mismatch mentioning 'label', got: {err}"
    );

    // 3. Unknown parameter name must be rejected.
    let mut bad_param = BTreeMap::new();
    bad_param.insert(
        "m.check".to_string(),
        BTreeMap::from([
            ("threshold".to_string(), serde_json::json!(10)),
            ("label".to_string(), serde_json::json!("ok")),
            ("enabled".to_string(), serde_json::json!(true)),
            ("typo_param".to_string(), serde_json::json!("oops")),
        ]),
    );
    let err =
        siv_solver::merge_l0_package_with_params(&env, std::slice::from_ref(&file), &bad_param)
            .expect_err("unknown parameter name in [l2.params] must be rejected");
    assert!(
        err.to_string().contains("typo_param"),
        "expected error mentioning 'typo_param', got: {err}"
    );

    // 4. Unknown rule name in [l2.params] must be rejected.
    let mut bad_rule = BTreeMap::new();
    bad_rule.insert(
        "m.check".to_string(),
        BTreeMap::from([
            ("threshold".to_string(), serde_json::json!(10)),
            ("label".to_string(), serde_json::json!("ok")),
            ("enabled".to_string(), serde_json::json!(true)),
        ]),
    );
    bad_rule.insert(
        "m.nonexistent".to_string(),
        BTreeMap::from([("x".to_string(), serde_json::json!(1))]),
    );
    let err =
        siv_solver::merge_l0_package_with_params(&env, std::slice::from_ref(&file), &bad_rule)
            .expect_err("unknown rule name in [l2.params] must be rejected");
    assert!(
        err.to_string().contains("m.nonexistent"),
        "expected error mentioning 'm.nonexistent', got: {err}"
    );

    // 4b. Opaque rule in [l2.params] must be rejected with a clear message.
    let mut bad_opaque = BTreeMap::new();
    bad_opaque.insert(
        "m.check".to_string(),
        BTreeMap::from([
            ("threshold".to_string(), serde_json::json!(10)),
            ("label".to_string(), serde_json::json!("ok")),
            ("enabled".to_string(), serde_json::json!(true)),
        ]),
    );
    bad_opaque.insert(
        "m.heuristic".to_string(),
        BTreeMap::from([("x".to_string(), serde_json::json!(1))]),
    );
    let err =
        siv_solver::merge_l0_package_with_params(&env, std::slice::from_ref(&file), &bad_opaque)
            .expect_err("opaque rule in [l2.params] must be rejected");
    assert!(
        err.to_string().contains("m.heuristic") && err.to_string().contains("opaque"),
        "expected opaque-rule error mentioning 'm.heuristic', got: {err}"
    );

    // 5. Valid matching types succeed and preserve exact Int literal (not string-pool code).
    let mut valid = BTreeMap::new();
    valid.insert(
        "m.check".to_string(),
        BTreeMap::from([
            ("threshold".to_string(), serde_json::json!(10)),
            ("label".to_string(), serde_json::json!("ok")),
            ("enabled".to_string(), serde_json::json!(true)),
        ]),
    );
    let merged =
        siv_solver::merge_l0_package_with_params(&env, std::slice::from_ref(&file), &valid)
            .expect("valid [l2.params] should merge cleanly");
    assert_eq!(merged.rules.len(), 1);
    assert_eq!(merged.rules[0].params["threshold"], serde_json::json!(10));
}

#[test]
fn prohibition_uses_domain_for_reachability_and_composition_for_redundancy() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let model = |guard: &str, more: &str| {
        synth_model(&format!(
            r#"
        metamodel M {{ entity Call {{ raw: Bool }} }}
        prohibition rule m.no_raw on M {{ summary "s" docs "d" invariant {{ for c: Call when {guard} }} }}
        {more}"#
        ))
    };
    let dead = model("c.raw and not c.raw", "");
    let report = analyze_model(&dead, VerificationLevel::L0, &cfg).unwrap();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::DeadAntecedent
                && f.subject == "m.no_raw"
                && f.severity == FindingSeverity::Fail),
        "{report:#?}"
    );

    let redundant = model(
        "c.raw",
        r#"rule m.restrict on M { summary "s" docs "d" invariant { for c: Call assert not c.raw } }"#,
    );
    let report = analyze_model(&redundant, VerificationLevel::L0, &cfg).unwrap();
    assert!(!report.has_failures(false), "{report:#?}");
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::RedundantRule
                && f.subject == "m.no_raw"
                && f.severity == FindingSeverity::Warn),
        "{report:#?}"
    );

    let split = model(
        "c.raw",
        r#"prohibition rule m.no_safe on M { summary "s" docs "d" invariant { for c: Call when not c.raw } }"#,
    );
    let report = analyze_model(&split, VerificationLevel::L0, &cfg).unwrap();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::VacuousType && f.subject == "M.Call"),
        "{report:#?}"
    );
}

#[test]
fn total_prohibition_allows_empty_bound_subsets_but_cannot_mask_other_contradictions() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let analyze = |more: &str| {
        let mut model = synth_model(&format!(
            r#"
            metamodel M {{ entity Call {{ raw: Bool }} subset Legacy of Call }}
            prohibition rule m.no_calls on M {{ summary "s" docs "d" invariant {{ for c: Call }} }}
            {more}"#
        ));
        model.bound_classes.push(siv_solver::merger::BoundClass {
            temporal: false,
            id: "legacy".into(),
            source_type: "x.Func".into(),
            targets: vec!["M.Legacy".into()],
        });
        analyze_model(&model, VerificationLevel::L1, &cfg).unwrap()
    };
    let pass = analyze("");
    assert!(!pass.has_failures(true), "{pass:#?}");
    let impossible = analyze(
        r#"rule m.contra on M { summary "s" docs "d" invariant { for c: Legacy assert false } }"#,
    );
    assert!(
        impossible
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::DeadBoundClass && f.subject == "legacy"),
        "{impossible:#?}"
    );
    let conflict = analyze(
        r#"rule m.required on M { summary "s" docs "d" invariant { assert count(c: Call) > 0 } }"#,
    );
    assert!(
        conflict
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::GlobalUnsat),
        "{conflict:#?}"
    );
}

#[test]
fn guard_may_have_witnesses_outside_a_bound_subtype() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let mut model = synth_model(
        r#"
        metamodel M { entity Call { raw: Bool n: Int } subset Safe of Call }
        rule m.safe on M { summary "s" docs "d" invariant { for c: Safe assert not c.raw } }
        rule m.guarded on M { summary "s" docs "d" invariant { for c: Call when c.raw assert c.n > 0 } }
    "#,
    );
    let l0 = analyze_model(&model, VerificationLevel::L0, &cfg).unwrap();
    assert!(!l0.has_failures(true), "{l0:#?}");
    model.bound_classes.push(siv_solver::merger::BoundClass {
        temporal: false,
        id: "safe".into(),
        source_type: "x.Func".into(),
        targets: vec!["M.Safe".into()],
    });
    let l1 = analyze_model(&model, VerificationLevel::L1, &cfg).unwrap();
    assert!(!l1.has_failures(true), "{l1:#?}");
}

#[test]
fn total_bans_allow_ordinary_guarded_and_tuple_rules_but_do_not_hide_dead_guards() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let analyze = |invariant: &str| {
        let model = synth_model(&format!(
            r#"
            metamodel M {{ entity Call {{ raw: Bool }} subset Legacy of Call entity Site {{ line: Int }} }}
            prohibition rule m.no_calls on M {{ summary "s" docs "d" invariant {{ for c: Call }} }}
            rule m.ordinary on M {{ summary "s" docs "d" invariant {{ {invariant} }} }}
        "#
        ));
        analyze_model(&model, VerificationLevel::L0, &cfg).unwrap()
    };
    for invariant in [
        "for c: Call assert c.raw",
        "for c: Call when true assert c.raw",
        "for c: Legacy when true assert c.raw",
        "for s: Site, c: Legacy assert c.raw",
        "for c: Call, s: Site when c.raw assert s.line > 0",
    ] {
        let report = analyze(invariant);
        assert!(!report.has_failures(false), "{invariant}: {report:#?}");
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::RedundantRule && f.subject == "m.ordinary"),
            "{invariant}: {report:#?}"
        );
    }
    for invariant in [
        "for c: Call when c.raw and not c.raw assert c.raw",
        "for c: Legacy when c.raw assert not c.raw",
        "for c: Legacy, s: Site when s.line < 0 assert s.line > 0",
        "for s: Site, c: Call assert false",
    ] {
        let report = analyze(invariant);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::DeadAntecedent
                    && f.subject == "m.ordinary"
                    && f.severity == FindingSeverity::Fail),
            "{invariant}: {report:#?}"
        );
    }
}

#[test]
fn ban_on_a_fused_target_preserves_the_ordinary_cross_package_collision_check() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let analyze = |extra: &str| {
        let mut model = synth_model(&format!(
            r#"
            metamodel M {{ entity A {{ x: Int }} entity B {{ x: Int }} }}
            prohibition rule m.no_b on M {{ summary "s" docs "d" invariant {{ for b: B }} }}
            rule m.guard on M {{ summary "s" docs "d" invariant {{ for a: A when a.x > 0 assert a.x < 10 }} }}
            {extra}
        "#
        ));
        model.bound_classes.push(siv_solver::merger::BoundClass {
            temporal: false,
            id: "fused".into(),
            source_type: "x.Host".into(),
            targets: vec!["M.A".into(), "M.B".into()],
        });
        analyze_model(&model, VerificationLevel::L1, &cfg).unwrap()
    };
    let pass = analyze("");
    assert!(!pass.has_failures(false), "{pass:#?}");
    let conflict = analyze(
        r#"rule m.other on M { summary "s" docs "d" invariant { for b: B assert b.x <= 0 or b.x >= 10 } }"#,
    );
    assert!(
        conflict
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::DeadAntecedent && f.subject == "m.guard @ fused"),
        "{conflict:#?}"
    );
}

#[test]
fn cross_root_conflict_survives_subsetting_either_side_of_the_binding() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    for (domain, target) in [("A", "Part"), ("Part", "A"), ("Part", "Part")] {
        let mut model = synth_model(&format!(
            r#"
            metamodel M {{ entity A {{ x: Int }} subset Part of A entity B {{ x: Int }} }}
            rule m.guard on M {{ summary "s" docs "d" invariant {{ for a: {domain} when a.x > 0 assert a.x < 10 }} }}
            rule m.other on M {{ summary "s" docs "d" invariant {{ for b: B assert b.x <= 0 or b.x >= 10 }} }}
        "#
        ));
        model.bound_classes.push(siv_solver::merger::BoundClass {
            temporal: false,
            id: "fused".into(),
            source_type: "x.Host".into(),
            targets: vec![format!("M.{target}"), "M.B".into()],
        });
        let report = analyze_model(&model, VerificationLevel::L1, &cfg).unwrap();
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::DeadAntecedent && f.subject == "m.guard @ fused"),
            "domain={domain} target={target}: {report:#?}"
        );
    }
}

#[test]
fn prohibition_cannot_hide_a_conflicting_obligation() {
    if !require_z3() {
        return;
    }
    for (guard, assertion) in [("t.expired", "t.physical"), ("t.physical", "t.expired")] {
        let model = synth_model(&format!(
            r#"
            metamodel M {{ entity Table {{ expired: Bool physical: Bool }} }}
            prohibition rule m.policy on M {{ summary "s" docs "d" invariant {{ for t: Table when t.physical }} }}
            rule m.cleanup on M {{ summary "s" docs "d" invariant {{ for t: Table when {guard} assert {assertion} }} }}
        "#
        ));
        let cfg = SolverConfig {
            scope: 2,
            ..Default::default()
        };
        let report = analyze_model(&model, VerificationLevel::L1, &cfg).unwrap();
        if guard == "t.expired" {
            assert!(
                report
                    .findings
                    .iter()
                    .any(|f| f.kind == FindingKind::DeadAntecedent
                        && f.subject == "m.cleanup"
                        && f.unsat_core.len() == 2),
                "{report:#?}"
            );
        } else {
            assert!(!report.has_failures(false), "{report:#?}");
            assert!(
                report
                    .findings
                    .iter()
                    .any(|f| f.kind == FindingKind::RedundantRule && f.subject == "m.cleanup"),
                "{report:#?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn unknown_only_in_redundancy_warns_without_masking_consistency_errors() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = std::env::temp_dir().join(format!("siv_implication_{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mock = tmp.join("solver.sh");
    std::fs::write(
        &mock,
        r#"#!/bin/sh
reply=sat
while IFS= read -r line; do
    case "$line" in
        *'(define-fun siv_sweep_'*) reply=unknown ;;
        *'(check-sat)'*) echo "$reply" ;;
        *'(exit)'*) exit 0 ;;
    esac
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&mock, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = SolverConfig {
        binary: mock.to_string_lossy().into_owned(),
        scope: 2,
        timeout_ms: 1000,
    };
    let model = golden_model(&golden_project());
    let report = analyze_model(&model, VerificationLevel::L1, &cfg).unwrap();
    assert!(!report.has_failures(false), "{report:?}");
    assert!(report.has_failures(true));
    assert_eq!(report.findings.len(), model.rules.len());
    for f in report.findings {
        assert_eq!(f.kind, FindingKind::Inconclusive);
        assert_eq!(f.severity, FindingSeverity::Warn);
        assert!(f.message.contains("redundancy"));
        assert!(f.message.contains("scope=2"));
        assert!(f.message.contains("timeout_ms=1000"));
    }
    let runtime = analyze_runtime_l1(&model, &cfg, None).unwrap();
    assert!(runtime.findings.is_empty());
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn a_baseline_eligible_limit_cannot_make_temporal_progress_redundant() {
    if !require_z3() {
        return;
    }
    let source = r#"
metamodel Code { entity Function { complexity: Int } }
rule code.limit on Code {
  summary "Limit" docs "d.md"
  ALLOW
  invariant { for f: Function assert f.complexity <= 10 }
}
temporal rule code.progress on Code {
  summary "Progress" docs "d.md"
  invariant {
    for f: Function when exists(previous.f)
    assert f.complexity <= 10 or f.complexity <= previous.f.complexity
  }
}"#;
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    for guarded in [false, true] {
        let rule = if guarded {
            source
                .replace(
                    "exists(previous.f)",
                    "exists(previous.f) and f.complexity > 10",
                )
                .replace("f.complexity <= 10 or ", "")
        } else {
            source.to_owned()
        };
        for eligibility in [
            "",
            "allow baseline",
            "allow baseline when f.complexity <= baseline.f.complexity",
        ] {
            let mut model = synth_model(&rule.replace("ALLOW", eligibility));
            for _ in 0..2 {
                let report = analyze_model(&model, VerificationLevel::L0, &cfg).unwrap();
                let runtime = analyze_runtime_l1(&model, &cfg, None).unwrap();
                assert_eq!(
                    runtime.has_failures(false),
                    eligibility.is_empty() && guarded,
                    "{runtime:#?}"
                );
                if eligibility.is_empty() {
                    let [finding] = report.findings.as_slice() else {
                        panic!("{report:#?}")
                    };
                    let kind = if guarded {
                        FindingKind::DeadAntecedent
                    } else {
                        FindingKind::RedundantRule
                    };
                    assert_eq!(finding.kind, kind);
                    assert_eq!(finding.subject, "code.progress");
                } else {
                    // A frozen ceiling of 15 tolerates 12 -> 13, while progress rejects it.
                    assert!(!report.has_failures(true), "{report:#?}");
                }
                model.rules.reverse();
            }
        }
    }
}

#[test]
fn hard_rules_still_imply_both_hard_and_baseline_eligible_rules() {
    if !require_z3() {
        return;
    }
    let model = synth_model(
        r#"
metamodel M { entity Job { retries: Int } }
rule m.tight on M { summary "tight" docs "d" allow baseline invariant { for j: Job assert j.retries <= 1 } }
rule m.limit on M { summary "limit" docs "d" invariant { for j: Job assert j.retries <= 2 } }
rule m.weak on M { summary "weak" docs "d" invariant { for j: Job assert j.retries <= 3 } }
rule m.loose on M { summary "loose" docs "d" allow baseline invariant { for j: Job assert j.retries <= 4 } }
"#,
    );
    let report = analyze_model(&model, VerificationLevel::L0, &SolverConfig::default()).unwrap();
    let mut subjects = Vec::new();
    for finding in &report.findings {
        assert_eq!(finding.kind, FindingKind::RedundantRule, "{report:#?}");
        assert!(
            finding
                .message
                .contains("remaining rules that disallow baselines")
        );
        assert!(!finding.unsat_core.is_empty());
        assert!(
            finding
                .unsat_core
                .iter()
                .all(|r| r == "rule:m.limit" || r == "rule:m.weak")
        );
        subjects.push(finding.subject.as_str());
    }
    subjects.sort_unstable();
    assert_eq!(subjects, ["m.loose", "m.weak"]);
}

#[test]
fn consistency_still_rejects_contradictions_with_baseline_eligible_rules() {
    if !require_z3() {
        return;
    }
    let model = synth_model(
        r#"
metamodel M { entity Job { retries: Int } }
rule m.limit on M { summary "limit" docs "d" allow baseline invariant { for j: Job assert j.retries <= 1 } }
rule m.floor on M { summary "floor" docs "d" invariant { for j: Job assert j.retries > 1 } }
"#,
    );
    let cfg = SolverConfig::default();
    for report in [
        analyze_model(&model, VerificationLevel::L0, &cfg).unwrap(),
        analyze_runtime_l1(&model, &cfg, None).unwrap(),
    ] {
        assert!(report.has_failures(false), "{report:#?}");
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == FindingKind::VacuousType
                    && f.unsat_core.iter().any(|s| s == "rule:m.limit")
                    && f.unsat_core.iter().any(|s| s == "rule:m.floor")),
            "{report:#?}"
        );
    }
}

#[test]
fn eligible_limits_never_hide_invalid_guards_or_conflicting_obligations() {
    if !require_z3() {
        return;
    }
    let source = r#"
metamodel M { entity Job { retries: Int } }
rule m.limit on M { summary "limit" docs "d" allow baseline invariant { for j: Job assert j.retries <= 10 } }
rule m.guard on M { summary "guard" docs "d" allow baseline invariant { for j: Job when CONDITION } }
"#;
    for ban in [
        "",
        r#"prohibition rule m.ban on M { summary "ban" docs "d" invariant { for j: Job when j.retries == 42 } }"#,
    ] {
        for (condition, dead) in [
            ("j.retries > 10 assert j.retries < 20", false),
            (
                "j.retries > 10 and j.retries < 10 assert j.retries < 20",
                true,
            ),
            // The target itself permits baselines. Its own obligation still applies.
            ("j.retries > 10 assert j.retries <= 10", true),
            // A subject with retries == 10 can enter the guard under the limit.
            // It is the obligation, not the guard, that contradicts the limit.
            ("j.retries >= 10 assert j.retries > 10", true),
        ] {
            let model = synth_model(&(source.replace("CONDITION", condition) + ban));
            let report = analyze_runtime_l1(&model, &SolverConfig::default(), None).unwrap();
            assert_eq!(
                report.has_failures(false),
                dead,
                "{condition}, {ban}, {report:#?}"
            );
            assert_eq!(
                report
                    .findings
                    .iter()
                    .any(|f| f.kind == FindingKind::DeadAntecedent && f.subject == "m.guard"),
                dead,
                "{report:#?}"
            );
        }
    }
}

#[test]
fn permission_does_not_relax_an_unconditional_tuple_domain() {
    if !require_z3() {
        return;
    }
    let model = synth_model(
        r#"
metamodel M { entity A { n: Int } entity B { n: Int } }
rule m.bound on M { summary "limit" docs "d" allow baseline invariant { assert count(a: A) + count(b: B) <= 1 } }
rule m.cross on M { summary "tuple" docs "d" invariant { for a: A, b: B assert a.n >= b.n } }
"#,
    );
    let report = analyze_runtime_l1(&model, &SolverConfig::default(), None).unwrap();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::DeadAntecedent && f.subject == "m.cross"),
        "{report:#?}"
    );
}
