use siv_ir::backend::{BACKEND_SCHEMA_VERSION, BackendInput};
use siv_ir::fact::FactRecord;
use siv_ir::manifest::{BackendExecution, BackendManifest, ExtractorRuntimeConfig};
use siv_ir::verdict::{BackendVerdict, ErrorKind, L2Tier, Regime, VerdictStatus};
use siv_l2::synth::z3_model_to_facts;
use siv_l2::{
    DiscrepancyKind, MAX_DISCREPANCY_SAMPLES, certify_extractor_package, certify_ruleset_package,
    certify_ruleset_package_with_oracle_tamper,
};
use siv_runner::{run_formal_backend, run_wasm_backend};
use siv_solver::merger::MergedModel;
use siv_solver::{SolverConfig, merge_l0_package, synthesize_models};
use siv_store::FactStore;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn pkg_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/golden-set/packages")
        .join(name)
}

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

fn write_wat_fixture(wat: &str, out_path: &Path) {
    std::fs::write(out_path, wat).expect("failed writing .wat fixture");
}

#[test]
fn certifies_golden_set_timeout_chain_in_configured_mode() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let report = certify_ruleset_package(&pkg_path("timeout-chain"), &cfg, 5)
        .expect("L2 certification should succeed");
    assert!(report.certified, "report: {report:#?}");
    assert!(report.l0_passed);
    assert_eq!(report.scenarios.len(), 2);
    assert!(report.scenarios.iter().all(|s| s.passed));

    let dir = pkg_path("timeout-chain").join("backends/wasm-timeout-checker");
    assert!(dir.join("backend.template.toml").is_file());
    assert_eq!(report.backends.len(), 1);
    if !dir.join("backend.toml").is_file() {
        let decl = &report.backends[0];
        assert_eq!(decl.backend_id, "declarative:timeout_chain.ordered");
        assert_eq!(decl.tier, L2Tier::DeclarativeExact);
        assert!(decl.certified && decl.artifact_key.is_none());
        assert_eq!(decl.semantics_mismatches, 0);
        assert!(decl.positive_worlds_tested > 0 && decl.negative_worlds_tested > 0);
        return;
    }
    assert!(dir.join("checker.wasm").is_file());
    let wasm = report
        .backends
        .iter()
        .find(|b| b.backend_id == "wasm-timeout-checker")
        .expect("wasm-timeout-checker summary should be present");
    assert_eq!(wasm.tier, L2Tier::Differential);
    assert!(wasm.differential_worlds_tested >= 10);
    assert_eq!(wasm.false_positives, 0);
    assert_eq!(wasm.false_negatives, 0);
    assert_eq!(wasm.technical_errors, 0);
    assert_eq!(wasm.semantics_mismatches, 0);
    assert!(wasm.certified);
    // Every positive world exercises the rule's `when` guard (the old synthesis produced worlds
    // without a single Worker) and the counts only include worlds that were really compared.
    assert_eq!(wasm.positive_worlds_tested, 5);
    assert_eq!(wasm.positive_worlds_exercising_guard, 5);
    assert_eq!(wasm.negative_worlds_tested, 5);
    assert!(wasm.differential_worlds_tested > 10);

    // Certified package -> the Back-end is entitled to a deterministic artifact bound to its inputs
    let key = wasm
        .artifact_key
        .clone()
        .expect("artifact key for certified backend");
    assert_eq!(key.len(), 64);
    let artifact = wasm.artifact().unwrap().expect("artifact");
    assert_eq!(artifact.key, key);
    assert_eq!(artifact.tier, L2Tier::Differential);
    assert_eq!(artifact.inputs.rule, "timeout_chain.ordered");
    assert_eq!(artifact.inputs.backend_id, "wasm-timeout-checker");
    let again = certify_ruleset_package(&pkg_path("timeout-chain"), &cfg, 5).unwrap();
    assert_eq!(
        again
            .backends
            .iter()
            .find(|b| b.backend_id == "wasm-timeout-checker")
            .unwrap()
            .artifact_key,
        Some(key),
        "artifact key must be deterministic across certification runs"
    );
}

#[test]
fn certifies_golden_set_multi_tenant_declarative_exact() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let report = certify_ruleset_package(&pkg_path("multi-tenant"), &cfg, 4)
        .expect("L2 certification should succeed");
    assert!(report.certified, "report: {report:#?}");
    assert_eq!(report.scenarios.len(), 4);
    assert!(
        report
            .backends
            .iter()
            .all(|b| b.tier == L2Tier::DeclarativeExact)
    );
    // Declarative Back-ends are exact by construction: no artifact is ever written for them
    assert!(report.backends.iter().all(|b| b.artifact_key.is_none()));
}

#[test]
fn differential_testing_catches_buggy_wasm_backend_as_fn() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_buggy_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let backend_dir = tmp.join("backends/buggy");
    std::fs::create_dir_all(&backend_dir).unwrap();
    std::fs::create_dir_all(tmp.join("rules")).unwrap();

    // Copy timeout-chain metamodel & rule (no author scenarios — pure Z3 differential test!)
    for rel in ["siv.ruleset.toml", "metamodel.siv", "rules/ordered.siv"] {
        std::fs::copy(pkg_path("timeout-chain").join(rel), tmp.join(rel)).unwrap();
    }

    // Buggy Back-end: well-formed protocol, but always claims `done`/`pass` without ever
    // reporting a finding — classic False Negative! (A module that emitted *nothing* would
    // now be ERROR/invalid_output per ADR-005 Amendment 1, not a silent PASS.)
    write_wat_fixture(
        r#"(module
  (import "wasi_snapshot_preview1" "fd_write"
    (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 64) "\80\00\00\00\20\00\00\00")
  (data (i32.const 128) "{\"kind\":\"done\",\"status\":\"pass\"}\n")
  (func (export "_start")
    (drop (call $fd_write (i32.const 1) (i32.const 64) (i32.const 1) (i32.const 96)))
  )
)
"#,
        &backend_dir.join("buggy.wat"),
    );
    std::fs::write(
        backend_dir.join("backend.toml"),
        r#"
id = "buggy-always-pass"
rule = "timeout_chain.ordered"
kind = "programmatic"
regime = "exact_static"
entry = "buggy.wat"
timeout_ms = 2000
"#,
    )
    .unwrap();

    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let report = certify_ruleset_package(&tmp, &cfg, 4).unwrap();
    assert!(
        !report.certified,
        "buggy backend must fail L2 certification"
    );
    let b = &report.backends[0];
    assert!(
        b.artifact_key.is_none() && b.artifact().unwrap().is_none(),
        "a failing backend must not be entitled to an artifact"
    );
    assert!(
        b.certification.is_some(),
        "inputs are still reported so a stale artifact can be revoked"
    );
    assert!(b.false_negatives > 0, "should classify bug as FN: {b:#?}");
    assert_eq!(b.false_positives, 0);
    assert!(
        b.discrepancies
            .iter()
            .any(|d| d.kind == DiscrepancyKind::Fn && d.source.starts_with("z3:negative"))
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn l2_reports_silent_wasm_backend_as_technical_error_not_false_negative() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_silent_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let backend_dir = tmp.join("backends/silent");
    std::fs::create_dir_all(&backend_dir).unwrap();
    std::fs::create_dir_all(tmp.join("rules")).unwrap();
    for rel in ["siv.ruleset.toml", "metamodel.siv", "rules/ordered.siv"] {
        std::fs::copy(pkg_path("timeout-chain").join(rel), tmp.join(rel)).unwrap();
    }

    // Exits 0 with empty stdout (e.g. a backend that swallowed its own crash).
    // ADR-005 Amendment 1: this is ERROR/invalid_output, never a PASS (hence never an "FN").
    write_wat_fixture(
        "(module (func (export \"_start\")))\n",
        &backend_dir.join("silent.wat"),
    );
    std::fs::write(
        backend_dir.join("backend.toml"),
        r#"
id = "silent-backend"
rule = "timeout_chain.ordered"
kind = "programmatic"
regime = "exact_static"
entry = "silent.wat"
timeout_ms = 2000
"#,
    )
    .unwrap();

    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let report = certify_ruleset_package(&tmp, &cfg, 4).unwrap();
    assert!(!report.certified, "silent backend must not certify");
    let b = &report.backends[0];
    assert_eq!(
        b.false_negatives, 0,
        "silence is an error, not a PASS: {b:#?}"
    );
    assert!(b.technical_errors > 0, "{b:#?}");
    assert!(
        b.discrepancies
            .iter()
            .any(|d| d.kind == DiscrepancyKind::Error
                && d.detail.contains("InvalidOutput")
                && d.detail.contains("missing closing record")),
        "{b:#?}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn wasm_sandbox_enforces_timeout_and_blocks_filesystem() {
    let tmp = std::env::temp_dir().join(format!("siv_wasm_sandbox_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let empty_input = BackendInput {
        schema_version: BACKEND_SCHEMA_VERSION,
        rule: "test.rule".into(),
        params: BTreeMap::new(),
        entities: vec![],
        relations: vec![],
    };

    // 1. Infinite loop must be killed by epoch deadline with ErrorKind::Timeout
    write_wat_fixture(
        r#"(module
  (func (export "_start")
    (loop $l
      (br $l)
    )
  )
)
"#,
        &tmp.join("hang.wat"),
    );
    let hang_manifest = BackendManifest {
        id: "hang-test".into(),
        rule: "test.rule".into(),
        execution: BackendExecution::Programmatic {
            entry: "hang.wat".into(),
        },
        regime: Regime::ExactStatic,
        blind_spots: vec![],
        error_direction: None,
        timeout_ms: 150,
        memory_limit_mb: None,
    };
    let v_hang = run_wasm_backend(&tmp, &hang_manifest, &empty_input, L2Tier::Empirical);
    assert_eq!(v_hang.status, VerdictStatus::Error);
    assert_eq!(v_hang.error.as_ref().unwrap().kind, ErrorKind::Timeout);

    // 2. Filesystem escape attempt must fail inside zero-preopen WASI sandbox.
    // iovecs (one `fd_write` each: WASI preview1 writes a single buffer per call):
    // [64] leak finding, [72] `done`/`fail`, [80] `done`/`pass`.
    // Preopen visible  -> finding + done(fail); sandboxed (expected) -> done(pass).
    write_wat_fixture(
        r#"(module
  (import "wasi_snapshot_preview1" "fd_prestat_get"
    (func $fd_prestat_get (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write"
    (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 64) "\80\00\00\00\3d\00\00\00\c0\00\00\00\20\00\00\00\e0\00\00\00\20\00\00\00")
  (data (i32.const 128) "{\"kind\":\"finding\",\"entity_id\":\"leak\",\"message\":\"preopen_ok\"}\n")
  (data (i32.const 192) "{\"kind\":\"done\",\"status\":\"fail\"}\n")
  (data (i32.const 224) "{\"kind\":\"done\",\"status\":\"pass\"}\n")
  (func (export "_start")
    (if (i32.eqz (call $fd_prestat_get (i32.const 3) (i32.const 0)))
      (then
        (drop (call $fd_write (i32.const 1) (i32.const 64) (i32.const 1) (i32.const 96)))
        (drop (call $fd_write (i32.const 1) (i32.const 72) (i32.const 1) (i32.const 96)))
      )
      (else
        (drop (call $fd_write (i32.const 1) (i32.const 80) (i32.const 1) (i32.const 96)))
      )
    )
  )
)
"#,
        &tmp.join("escape.wat"),
    );
    let esc_manifest = BackendManifest {
        id: "escape-test".into(),
        rule: "test.rule".into(),
        execution: BackendExecution::Programmatic {
            entry: "escape.wat".into(),
        },
        regime: Regime::ExactStatic,
        blind_spots: vec![],
        error_direction: None,
        timeout_ms: 2000,
        memory_limit_mb: None,
    };
    let v_esc = run_wasm_backend(&tmp, &esc_manifest, &empty_input, L2Tier::Empirical);
    assert_eq!(
        v_esc.status,
        VerdictStatus::Pass,
        "WASI sandbox escape check must exit cleanly with Pass (not Error): {v_esc:#?}"
    );
    assert!(
        v_esc.error.is_none(),
        "WASI sandbox check should not error: {:?}",
        v_esc.error
    );
    assert!(
        v_esc.findings.is_empty(),
        "WASI sandbox must expose zero preopened directories (fd_prestat_get(3) must fail)"
    );

    // 3. Positive control: identical WAT module writing the leak finding + `done`/`fail`
    // unconditionally MUST report 1 finding, proving the leak-reporting path in test #2
    // is genuinely reachable.
    write_wat_fixture(
        r#"(module
  (import "wasi_snapshot_preview1" "fd_write"
    (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 64) "\80\00\00\00\3d\00\00\00\c0\00\00\00\20\00\00\00")
  (data (i32.const 128) "{\"kind\":\"finding\",\"entity_id\":\"leak\",\"message\":\"preopen_ok\"}\n")
  (data (i32.const 192) "{\"kind\":\"done\",\"status\":\"fail\"}\n")
  (func (export "_start")
    (drop (call $fd_write (i32.const 1) (i32.const 64) (i32.const 1) (i32.const 96)))
    (drop (call $fd_write (i32.const 1) (i32.const 72) (i32.const 1) (i32.const 96)))
  )
)
"#,
        &tmp.join("escape_positive_control.wat"),
    );
    let ctrl_manifest = BackendManifest {
        id: "escape-positive-control".into(),
        rule: "test.rule".into(),
        execution: BackendExecution::Programmatic {
            entry: "escape_positive_control.wat".into(),
        },
        regime: Regime::ExactStatic,
        blind_spots: vec![],
        error_direction: None,
        timeout_ms: 2000,
        memory_limit_mb: None,
    };
    let v_ctrl = run_wasm_backend(&tmp, &ctrl_manifest, &empty_input, L2Tier::Empirical);
    assert_eq!(v_ctrl.status, VerdictStatus::Fail, "{v_ctrl:#?}");
    assert_eq!(v_ctrl.findings.len(), 1);
    assert_eq!(v_ctrl.findings[0].entity_id, "leak");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn formal_subprocess_backend_returns_trace_and_enforces_timeout() {
    let empty_input = BackendInput {
        schema_version: BACKEND_SCHEMA_VERSION,
        rule: "proto.no_deadlock".into(),
        params: BTreeMap::new(),
        entities: vec![],
        relations: vec![],
    };

    // 1. Counterexample trace propagation
    let m_trace = BackendManifest {
        id: "mock-quint".into(),
        rule: "proto.no_deadlock".into(),
        execution: BackendExecution::Formal {
            command: vec![
                "sh".into(),
                "-c".into(),
                r#"echo '{"kind":"finding","entity_id":"sm:retry","message":"deadlock reached","source_file":"retry.qnt","line":42,"trace":["Idle","Retrying","Deadlocked"]}'; echo '{"kind":"done","status":"fail"}'"#.into(),
            ],
        },
        regime: Regime::ExactStatic,
        blind_spots: vec![],
        error_direction: None,
        timeout_ms: 2000,
        memory_limit_mb: None,
    };
    let v_trace = run_formal_backend(Path::new("."), &m_trace, &empty_input, L2Tier::Differential);
    assert_eq!(v_trace.status, VerdictStatus::Fail);
    assert_eq!(v_trace.findings.len(), 1);
    assert!(
        v_trace.findings[0]
            .message
            .contains("[trace: Idle -> Retrying -> Deadlocked]")
    );

    // 2. Timeout enforcement on hung formal tool
    let m_slow = BackendManifest {
        id: "slow-formal".into(),
        rule: "proto.no_deadlock".into(),
        execution: BackendExecution::Formal {
            command: vec!["sh".into(), "-c".into(), "sleep 2".into()],
        },
        regime: Regime::ExactStatic,
        blind_spots: vec![],
        error_direction: None,
        timeout_ms: 100,
        memory_limit_mb: None,
    };
    let v_slow = run_formal_backend(Path::new("."), &m_slow, &empty_input, L2Tier::Differential);
    assert_eq!(v_slow.status, VerdictStatus::Error);
    assert_eq!(v_slow.error.as_ref().unwrap().kind, ErrorKind::Timeout);
}

#[test]
fn extractor_l2_rejects_facts_violating_schema_siv() {
    let tmp = std::env::temp_dir().join(format!("siv_l2_schema_bad_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("src")).unwrap();
    std::fs::create_dir_all(tmp.join("l2/fixtures/small/input")).unwrap();

    std::fs::write(
        tmp.join("siv.extractor.toml"),
        r#"[package]
name = "bad-schema-ext"
version = "0.1.0"

[extractor]
dependencies = []
schema = "schema.siv"
cache_scope = "per_file"
file_patterns = ["**/*.txt"]
command = ["python3", "src/extract.py"]
"#,
    )
    .unwrap();
    std::fs::write(
        tmp.join("schema.siv"),
        "metamodel Demo { entity Widget { count: Int } }\n",
    )
    .unwrap();
    // Emits a String for `count` (declared Int) and an undeclared attribute `extra`!
    let bad_fact = r#"{"attrs":{"count":"not_an_int","extra":true},"id":"w:1","kind":"entity","line":1,"source_file":"a.txt","type":"Demo.Widget"}"#;
    std::fs::write(tmp.join("src/extract.py"), format!("print('{bad_fact}')\n")).unwrap();
    std::fs::write(tmp.join("l2/fixtures/small/input/a.txt"), "hello\n").unwrap();
    std::fs::write(
        tmp.join("l2/fixtures/small/expected.facts.jsonl"),
        format!("{bad_fact}\n"),
    )
    .unwrap();

    let report = siv_l2::certify_extractor_package(&tmp).expect("certifier should run");
    assert!(report.schema_checked);
    assert!(
        !report.certified,
        "extractor violating schema.siv must fail L2"
    );
    assert!(
        report
            .schema_violations
            .iter()
            .any(|v| v.contains("attribute 'count' expects Int")),
        "violations: {:#?}",
        report.schema_violations
    );
    assert!(
        report
            .schema_violations
            .iter()
            .any(|v| v.contains("undeclared attribute 'extra'")),
        "violations: {:#?}",
        report.schema_violations
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------------------------------------------------------------------------------------------
// A-L2-1: synthesized worlds exercise the rule and are observably distinct
// ---------------------------------------------------------------------------------------------

fn single_rule_model(pkg: &Path, rule: &str) -> MergedModel {
    let loaded = siv_pkg::load_ruleset_package(pkg).expect("package loads");
    let env = siv_lang::typecheck_files(&loaded.files).expect("package typechecks");
    let merged = merge_l0_package(&env, &loaded.files).expect("package merges");
    let target = merged
        .rules
        .iter()
        .find(|r| r.name == rule)
        .expect("rule exists")
        .clone();
    MergedModel {
        env: merged.env.clone(),
        rules: vec![target],
        bound_classes: Vec::new(),
        bound_relations: Vec::new(),
        exceptions: Vec::new(),
        inactive_exceptions: Vec::new(),
        opaque_rules: Vec::new(),
    }
}

fn world_signature(facts: &[FactRecord]) -> String {
    let mut lines: Vec<String> = facts
        .iter()
        .map(|f| serde_json::to_string(f).unwrap())
        .collect();
    lines.sort();
    lines.join("\n")
}

#[test]
fn timeout_chain_positive_worlds_exercise_the_guard_and_are_distinct() {
    if !require_z3() {
        return;
    }
    let model = single_rule_model(&pkg_path("timeout-chain"), "timeout_chain.ordered");
    for scope in [2usize, 3, 4] {
        let cfg = SolverConfig {
            scope,
            ..Default::default()
        };
        let models = synthesize_models(&model, 6, false, &cfg).unwrap();
        assert!(models.len() >= 2, "scope {scope}: {} worlds", models.len());
        let mut seen = std::collections::BTreeSet::new();
        for m in &models {
            let facts = z3_model_to_facts(&model, scope, m).records;
            let has_ty = |suffix: &str| {
                facts.iter().any(
                    |f| matches!(f, FactRecord::Entity { fact_type, .. } if fact_type.ends_with(suffix)),
                )
            };
            // `when gateway.fronts(worker) and ingress.exposes(gateway)` holds at least once:
            // the old synthesis returned worlds without a single Worker.
            assert!(
                has_ty(".Worker") && has_ty(".Gateway") && has_ty(".Ingress"),
                "{facts:#?}"
            );
            for rel in ["fronts", "exposes"] {
                assert!(
                    facts.iter().any(
                        |f| matches!(f, FactRecord::Relation { name, .. } if name.ends_with(rel))
                    ),
                    "scope {scope}: world without `{rel}`: {facts:#?}"
                );
            }
            assert!(
                seen.insert(world_signature(&facts)),
                "scope {scope}: repeated observable world: {facts:#?}"
            );
        }
    }
}

#[test]
fn timeout_chain_negative_worlds_violate_the_rule_and_are_distinct() {
    if !require_z3() {
        return;
    }
    let model = single_rule_model(&pkg_path("timeout-chain"), "timeout_chain.ordered");
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let models = synthesize_models(&model, 6, true, &cfg).unwrap();
    assert_eq!(models.len(), 6);
    let sigs: std::collections::BTreeSet<String> = models
        .iter()
        .map(|m| world_signature(&z3_model_to_facts(&model, 3, m).records))
        .collect();
    assert_eq!(sigs.len(), 6, "negative worlds must be observably distinct");
}

// ---------------------------------------------------------------------------------------------
// Audit §3.6: SMT <-> SQL cross-check on every synthesized world
// ---------------------------------------------------------------------------------------------

#[test]
fn golden_set_packages_pass_the_smt_sql_cross_check() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    for pkg in ["timeout-chain", "multi-tenant", "retention"] {
        let report = certify_ruleset_package(&pkg_path(pkg), &cfg, 4)
            .unwrap_or_else(|e| panic!("{pkg}: {e}"));
        assert!(report.certified, "{pkg}: {report:#?}");
        assert!(!report.backends.is_empty());
        for b in &report.backends {
            assert_eq!(b.semantics_mismatches, 0, "{pkg}/{}: {b:#?}", b.backend_id);
            assert!(
                b.discrepancies
                    .iter()
                    .all(|d| d.kind != DiscrepancyKind::SemanticsMismatch)
            );
            // Z3 worlds really were cross-checked, and every positive one exercised the guard
            assert!(
                b.positive_worlds_tested > 0,
                "{pkg}/{}: {b:#?}",
                b.backend_id
            );
            assert!(
                b.negative_worlds_tested > 0,
                "{pkg}/{}: {b:#?}",
                b.backend_id
            );
            assert_eq!(
                b.positive_worlds_exercising_guard, b.positive_worlds_tested,
                "{pkg}/{}: {b:#?}",
                b.backend_id
            );
        }
    }
}

fn tamper_world(
    only: &'static str,
    f: impl Fn(BackendVerdict) -> BackendVerdict + 'static,
) -> impl Fn(&str, BackendVerdict) -> BackendVerdict {
    move |source, verdict| {
        if source == only { f(verdict) } else { verdict }
    }
}

#[test]
fn smt_sql_disagreement_is_a_semantics_mismatch_not_a_backend_defect() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    // Pretend the SQL oracle disagrees with Z3 on one positive and one negative world.
    let flip_pos = tamper_world("z3:positive@2#0", |mut v| {
        v.status = VerdictStatus::Fail;
        v
    });
    let flip_neg = tamper_world("z3:negative@2#0", |mut v| {
        v.status = VerdictStatus::Pass;
        v
    });
    let tamper = move |src: &str, v: BackendVerdict| flip_neg(src, flip_pos(src, v));
    let report =
        certify_ruleset_package_with_oracle_tamper(&pkg_path("timeout-chain"), &cfg, 4, &tamper)
            .unwrap();

    assert!(
        !report.certified,
        "a semantics mismatch must fail certification: {report:#?}"
    );
    let b = &report.backends[0];
    assert!(!b.certified);
    assert_eq!(b.semantics_mismatches, 2, "{b:#?}");
    // Not attributed to the Back-end
    assert_eq!(
        (b.false_positives, b.false_negatives, b.technical_errors),
        (0, 0, 0),
        "{b:#?}"
    );
    // Mismatching worlds are not compared against the Back-end nor counted as tested
    assert_eq!(b.positive_worlds_tested, 3, "{b:#?}");
    assert_eq!(b.negative_worlds_tested, 3, "{b:#?}");
    assert_eq!(b.positive_worlds_exercising_guard, 3, "{b:#?}");
    assert!(
        b.artifact_key.is_none() && b.artifact().unwrap().is_none(),
        "no artifact for an uncertified package"
    );

    let mismatches: Vec<_> = b
        .discrepancies
        .iter()
        .filter(|d| d.kind == DiscrepancyKind::SemanticsMismatch)
        .collect();
    assert_eq!(mismatches.len(), 2);
    let pos = mismatches
        .iter()
        .find(|d| d.source == "z3:positive@2#0")
        .expect("positive mismatch sample");
    // The report shows the rule and the world facts
    assert!(
        pos.detail.contains("SMT/SQL semantics mismatch"),
        "{pos:#?}"
    );
    assert!(pos.detail.contains("not attributable to the Back-end"));
    assert!(pos.detail.contains("rule timeout_chain.ordered"));
    assert!(
        pos.detail
            .contains("worker.timeout_ms < gateway.timeout_ms")
    );
    assert!(pos.detail.contains("\"kind\":\"entity\""));
    assert!(pos.detail.contains("\"kind\":\"relation\""));

    // JSON surface: a distinct, clearly labeled kind
    let json = serde_json::to_value(pos).unwrap();
    assert_eq!(json["kind"], "SEMANTICS_MISMATCH");
}

#[test]
fn positive_world_whose_guard_is_unexercised_in_sql_is_a_semantics_mismatch() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let tamper = tamper_world("z3:positive@3#1", |mut v| {
        v.entities_evaluated = Some(0);
        v
    });
    let report =
        certify_ruleset_package_with_oracle_tamper(&pkg_path("timeout-chain"), &cfg, 4, &tamper)
            .unwrap();
    assert!(!report.certified);
    let b = &report.backends[0];
    assert_eq!(b.semantics_mismatches, 1, "{b:#?}");
    assert_eq!(b.positive_worlds_exercising_guard, b.positive_worlds_tested);
    assert!(
        b.discrepancies
            .iter()
            .any(|d| d.kind == DiscrepancyKind::SemanticsMismatch
                && d.detail.contains("exercises the rule's guard")),
        "{b:#?}"
    );
}

#[test]
fn declarative_only_rules_are_cross_checked_too() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let tamper = tamper_world("z3:negative@2#0", |mut v| {
        v.status = VerdictStatus::Pass;
        v
    });
    // `retention` has a single declarative rule and no Back-end: every row is tampered by label
    let report =
        certify_ruleset_package_with_oracle_tamper(&pkg_path("retention"), &cfg, 4, &tamper)
            .unwrap();
    assert!(!report.certified, "{report:#?}");
    let b = &report.backends[0];
    assert_eq!(b.tier, L2Tier::DeclarativeExact);
    assert_eq!(b.semantics_mismatches, 1, "{b:#?}");
    assert!(!b.certified);
}

#[test]
fn discrepancy_samples_are_capped_but_counters_are_not() {
    if !require_z3() {
        return;
    }
    // Always-pass Back-end on timeout-chain: every negative world and failing scenario is an FN.
    let tmp = std::env::temp_dir().join(format!("siv_l2_cap_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let backend_dir = tmp.join("backends/buggy");
    std::fs::create_dir_all(&backend_dir).unwrap();
    std::fs::create_dir_all(tmp.join("rules")).unwrap();
    for rel in ["siv.ruleset.toml", "metamodel.siv", "rules/ordered.siv"] {
        std::fs::copy(pkg_path("timeout-chain").join(rel), tmp.join(rel)).unwrap();
    }
    std::fs::write(
        backend_dir.join("check.py"),
        "import json\nprint(json.dumps({'kind': 'done', 'status': 'pass'}))\n",
    )
    .unwrap();
    std::fs::write(
        backend_dir.join("backend.toml"),
        "id = \"always-pass\"\nrule = \"timeout_chain.ordered\"\nkind = \"formal\"\nregime = \"exact_static\"\ncommand = [\"python3\", \"check.py\"]\ntimeout_ms = 10000\n",
    )
    .unwrap();
    let cfg = SolverConfig {
        scope: 5,
        ..Default::default()
    };
    let report = certify_ruleset_package(&tmp, &cfg, 14).unwrap();
    let b = &report.backends[0];
    assert!(!b.certified);
    // Worlds are drawn round-robin from every scope 2..=5 (ADR-007), so the capped samples span
    // the whole range.
    for k in 2..=5 {
        assert!(
            b.discrepancies
                .iter()
                .any(|d| d.source.starts_with(&format!("z3:negative@{k}#"))),
            "no sample from scope {k}: {:#?}",
            b.discrepancies
                .iter()
                .map(|d| &d.source)
                .collect::<Vec<_>>()
        );
    }
    assert!(
        b.false_negatives > MAX_DISCREPANCY_SAMPLES,
        "need more discrepancies than the cap: {}",
        b.false_negatives
    );
    assert_eq!(b.discrepancies.len(), MAX_DISCREPANCY_SAMPLES);
    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------------------------------------------------------------------------------------------
// M-L2-1: Tier 1 compares a Back-end with its own rule, not with the package `expect`
// ---------------------------------------------------------------------------------------------

const POSITIVE_V_PY: &str = r#"import json, sys

data = json.load(sys.stdin)
failed = False
for e in data["entities"]:
    v = e["attrs"].get("v")
    if v is not None and v <= 0:
        failed = True
        print(json.dumps({"kind": "finding", "entity_id": e["id"], "message": "v must be > 0"}))
print(json.dumps({"kind": "done", "status": "fail" if failed else "pass"}))
"#;

const ALWAYS_PASS_PY: &str = "import json\nprint(json.dumps({'kind': 'done', 'status': 'pass'}))\n";

/// Two-rule package: `m.v_positive` (`v > 0`, custom Back-end) and `m.w_positive` (`w > 0`,
/// declarative). Scenarios violate only `w` (`only_w_bad`), only `v` (`only_v_bad`), or nothing.
fn write_two_rule_package(dir: &Path, v_backend_src: &str) {
    let _ = std::fs::remove_dir_all(dir);
    let backend_dir = dir.join("backends/v-checker");
    std::fs::create_dir_all(dir.join("rules")).unwrap();
    std::fs::create_dir_all(dir.join("l2/scenarios")).unwrap();
    std::fs::create_dir_all(&backend_dir).unwrap();
    std::fs::write(
        dir.join("siv.ruleset.toml"),
        "[package]\nname = \"two-rules\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/v.siv\", \"rules/w.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int w: Int } }\n",
    )
    .unwrap();
    for (file, rule, field) in [("v", "m.v_positive", "v"), ("w", "m.w_positive", "w")] {
        std::fs::write(
            dir.join(format!("rules/{file}.siv")),
            format!(
                "rule {rule} on M {{\n  summary \"{field} > 0\"\n  docs \"d.md\"\n  invariant {{\n    for i: Item\n    assert i.{field} > 0\n  }}\n}}\n"
            ),
        )
        .unwrap();
    }
    std::fs::write(
        dir.join("l2/scenarios/ok.siv"),
        "scenario ok on M expect pass {\n  Item a { v: 1, w: 1 }\n}\n",
    )
    .unwrap();
    // Violates only `w_positive`: the package expectation is FAIL, the v-rule's is PASS
    std::fs::write(
        dir.join("l2/scenarios/only_w_bad.siv"),
        "scenario only_w_bad on M expect { m.v_positive: pass, m.w_positive: fail } {\n  Item a { v: 1, w: -1 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("l2/scenarios/only_v_bad.siv"),
        "scenario only_v_bad on M expect { m.v_positive: fail, m.w_positive: pass } {\n  Item a { v: -1, w: 1 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        backend_dir.join("backend.toml"),
        "id = \"v-checker\"\nrule = \"m.v_positive\"\nkind = \"formal\"\nregime = \"exact_static\"\ncommand = [\"python3\", \"check.py\"]\ntimeout_ms = 10000\n",
    )
    .unwrap();
    std::fs::write(backend_dir.join("check.py"), v_backend_src).unwrap();
}

#[test]
fn tier1_judges_a_backend_by_its_own_rule_in_multi_rule_packages() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_two_rules_{}", std::process::id()));
    write_two_rule_package(&tmp, POSITIVE_V_PY);
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let report = certify_ruleset_package(&tmp, &cfg, 3).unwrap();

    // The package expectation holds for the oracle (all three scenarios), as before
    assert_eq!(report.scenarios.len(), 3);
    assert!(report.scenarios.iter().all(|s| s.passed), "{report:#?}");
    let shared = report
        .scenarios
        .iter()
        .find(|s| s.name == "only_w_bad")
        .unwrap();
    assert_eq!(shared.observations.len(), 3);
    let by_rule = |name: &str| {
        shared
            .observations
            .iter()
            .filter(|o| o.rule == name)
            .count()
    };
    assert_eq!(by_rule("m.v_positive"), 2);
    assert_eq!(by_rule("m.w_positive"), 1);
    for o in &shared.observations {
        let failed = o.rule == "m.w_positive";
        assert_eq!(o.status == siv_ir::verdict::VerdictStatus::Fail, failed);
        assert_eq!(o.findings, usize::from(failed));
        if o.backend_id != "v-checker" {
            assert_eq!(o.entities_evaluated, Some(1));
        }
    }
    let mut legacy = serde_json::to_value(shared).unwrap();
    legacy.as_object_mut().unwrap().remove("observations");
    assert!(
        serde_json::from_value::<siv_l2::ScenarioOutcome>(legacy)
            .unwrap()
            .observations
            .is_empty()
    );
    // The correct v-Back-end passes `only_w_bad` (package expect FAIL, but the v-rule PASSES it)
    let v = report
        .backends
        .iter()
        .find(|b| b.backend_id == "v-checker")
        .unwrap();
    assert_eq!(v.scenarios_run, 3, "{v:#?}");
    assert_eq!(v.scenarios_failed, 0, "{v:#?}");
    assert_eq!(v.false_negatives, 0, "{v:#?}");
    assert!(v.certified, "{v:#?}");
    assert!(report.certified, "{report:#?}");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn tier1_still_catches_a_backend_that_misses_a_violation_of_its_own_rule() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_two_rules_bad_{}", std::process::id()));
    write_two_rule_package(&tmp, ALWAYS_PASS_PY);
    let cfg = SolverConfig {
        scope: 3,
        ..Default::default()
    };
    let report = certify_ruleset_package(&tmp, &cfg, 3).unwrap();
    let v = report
        .backends
        .iter()
        .find(|b| b.backend_id == "v-checker")
        .unwrap();
    assert!(!v.certified && !report.certified);
    // Exactly the scenario violating the v-rule is a false negative; `only_w_bad` is not
    let tier1: Vec<_> = v
        .discrepancies
        .iter()
        .filter(|d| d.source.starts_with("scenario:"))
        .collect();
    assert_eq!(
        tier1.iter().map(|d| d.source.as_str()).collect::<Vec<_>>(),
        ["scenario:only_v_bad"],
        "{v:#?}"
    );
    assert_eq!(tier1[0].kind, DiscrepancyKind::Fn);
    assert_eq!(v.scenarios_failed, 1);
    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------------------------------------------------------------------------------------------
// M-L2-3: incremental determinism modifies a real file and compares full records
// ---------------------------------------------------------------------------------------------

/// Per-file toy extractor over `*.txt`; `body` computes the record of one file as a Python dict
/// literal (variables `rel`, `name`, `seq`, `time`).
fn write_toy_extractor(dir: &Path, attrs_expr: &str, line_expr: &str, expected: &str) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("l2/fixtures/small/input")).unwrap();
    std::fs::write(
        dir.join("siv.extractor.toml"),
        "[package]\nname = \"toy-extractor\"\nversion = \"0.1.0\"\n\n[extractor]\ndependencies = []\nschema = \"schema.siv\"\ncache_scope = \"per_file\"\nfile_patterns = [\"**/*.txt\"]\ncommand = [\"python3\", \"src/extract.py\"]\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("schema.siv"),
        "metamodel Demo { entity Widget { n: Int } }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/extract.py"),
        format!(
            r#"import json, os, sys, time

payload = json.loads(sys.stdin.read() or "{{}}")
print(json.dumps({{"kind": "header", "schema_version": 1}}))
seq = 0
for target in payload["targets"]:
    rel = os.path.relpath(target["path"], payload["project_root"]).replace(os.sep, "/")
    name = os.path.basename(rel)
    size = os.path.getsize(target["path"])
    print(json.dumps({{
        "kind": "entity", "id": "w:" + name, "type": "Demo.Widget",
        "attrs": {attrs_expr}, "source_file": rel, "line": {line_expr},
    }}, sort_keys=True))
    seq += 1
"#
        ),
    )
    .unwrap();
    std::fs::write(dir.join("l2/fixtures/small/input/a.txt"), "alpha\n").unwrap();
    std::fs::write(dir.join("l2/fixtures/small/input/b.txt"), "beta\n").unwrap();
    std::fs::write(dir.join("l2/fixtures/small/expected.facts.jsonl"), expected).unwrap();
}

fn expected_widgets(n_a: i64, n_b: i64) -> String {
    let rec = |name: &str, n: i64| {
        format!(
            "{{\"attrs\":{{\"n\":{n}}},\"id\":\"w:{name}\",\"kind\":\"entity\",\"line\":1,\"source_file\":\"{name}\",\"type\":\"Demo.Widget\"}}\n"
        )
    };
    format!("{}{}", rec("a.txt", n_a), rec("b.txt", n_b))
}

#[test]
fn extractor_determinism_passes_for_a_pure_per_file_extractor() {
    let tmp = std::env::temp_dir().join(format!("siv_l2_toy_pure_{}", std::process::id()));
    // `n` = word length of the file name: depends only on the file itself
    write_toy_extractor(&tmp, "{\"n\": len(name)}", "1", &expected_widgets(5, 5));
    let report = certify_extractor_package(&tmp).unwrap();
    assert!(report.fixtures.iter().all(|f| f.passed), "{report:#?}");
    assert_eq!(
        report.incremental_determinism_passed,
        Some(true),
        "{report:#?}"
    );
    assert!(report.certified);
    let detail = report.incremental_determinism_detail.as_deref().unwrap();
    assert!(detail.contains("2 input file(s)"), "{detail}");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extractor_identity_determinism_is_root_order_and_cache_independent() {
    let root_a = std::env::temp_dir().join(format!("siv_l2_roots_a_{}", std::process::id()));
    let root_b = std::env::temp_dir().join(format!("siv_l2_roots_b_{}", std::process::id()));
    let expected = expected_widgets(5, 5);
    write_toy_extractor(&root_a, "{\"n\": len(name)}", "1", &expected);
    write_toy_extractor(&root_b, "{\"n\": len(name)}", "1", &expected);
    let input_b = root_b.join("l2/fixtures/small/input");
    let a = std::fs::read(input_b.join("a.txt")).unwrap();
    let b = std::fs::read(input_b.join("b.txt")).unwrap();
    std::fs::remove_file(input_b.join("a.txt")).unwrap();
    std::fs::remove_file(input_b.join("b.txt")).unwrap();
    std::fs::write(input_b.join("b.txt"), b).unwrap();
    std::fs::write(input_b.join("a.txt"), a).unwrap();

    let run = |root: &Path, no_cache: bool| {
        let pkg = siv_pkg::load_extractor_package(root).unwrap();
        let input = root.join("l2/fixtures/small/input");
        let rt = ExtractorRuntimeConfig {
            targets: vec![".".into()],
            trusted: true,
            ..Default::default()
        };
        let mut store = FactStore::open_in_memory().unwrap();
        siv_store::run_cli_extractor(&pkg.root, &pkg.manifest, &rt, &input, &mut store, no_cache)
            .unwrap();
        let mut facts = store
            .load_all_entities()
            .unwrap()
            .into_iter()
            .map(|e| {
                format!(
                    "{}|{}|{}",
                    e.id,
                    e.fact_type,
                    serde_json::to_string(&e.attrs).unwrap()
                )
            })
            .collect::<Vec<_>>();
        facts.extend(
            store
                .load_all_relations()
                .unwrap()
                .into_iter()
                .map(|r| format!("{}|{}|{}", r.name, r.from_id, r.to_ids.join(","))),
        );
        facts.sort();
        facts
    };
    let clean_a = run(&root_a, true);
    let clean_b = run(&root_b, true);
    assert_eq!(
        clean_a, clean_b,
        "clean roots and reversed file-creation order must agree on identity, types, attributes and endpoints"
    );
    assert_eq!(
        clean_a,
        run(&root_a, false),
        "cached cold execution must equal uncached execution"
    );
    assert_eq!(
        clean_a,
        run(&root_a, false),
        "cached repeat execution must preserve facts"
    );
    for root in [&root_a, &root_b] {
        let manifest_path = root.join("siv.extractor.toml");
        let manifest = std::fs::read_to_string(&manifest_path).unwrap();
        std::fs::write(&manifest_path, manifest.replace("per_file", "per_target")).unwrap();
    }
    let per_target_clean_a = run(&root_a, true);
    let per_target_clean_b = run(&root_b, true);
    assert_eq!(
        per_target_clean_a, per_target_clean_b,
        "per_target extractors must be independent of clean root and file-creation order"
    );
    assert_eq!(
        per_target_clean_a,
        run(&root_a, false),
        "cached per_target execution must equal uncached execution"
    );
    assert_eq!(
        per_target_clean_a,
        run(&root_a, false),
        "cached per_target repeat must preserve facts"
    );
    let _ = std::fs::remove_dir_all(root_a);
    let _ = std::fs::remove_dir_all(root_b);
}

#[test]
fn extractor_determinism_rejects_nondeterminism_invisible_to_ids_and_types() {
    let tmp = std::env::temp_dir().join(format!("siv_l2_toy_nondet_{}", std::process::id()));
    // A time-dependent line must fail both the fixture and the clean replay check.
    write_toy_extractor(
        &tmp,
        "{\"n\": len(name)}",
        "2 + time.time_ns() % 1000003",
        &expected_widgets(5, 5),
    );
    let report = certify_extractor_package(&tmp).unwrap();
    assert!(!report.fixtures[0].passed && report.fixtures[0].detail.contains("location:"));
    assert_eq!(
        report.incremental_determinism_passed,
        Some(false),
        "{report:#?}"
    );
    assert!(!report.certified);
    let detail = report.incremental_determinism_detail.as_deref().unwrap();
    assert!(
        detail.contains("two clean extractions of identical input differ"),
        "{detail}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extractor_determinism_rejects_output_that_depends_on_other_files() {
    let tmp = std::env::temp_dir().join(format!("siv_l2_toy_seq_{}", std::process::id()));
    // `n` is the file's position in the extraction batch: stable for a full run (a=0, b=1) but
    // different when only the edited file is re-extracted incrementally.
    write_toy_extractor(&tmp, "{\"n\": seq}", "1", &expected_widgets(0, 1));
    let report = certify_extractor_package(&tmp).unwrap();
    assert!(report.fixtures.iter().all(|f| f.passed), "{report:#?}");
    assert_eq!(
        report.incremental_determinism_passed,
        Some(false),
        "{report:#?}"
    );
    assert!(!report.certified);
    let detail = report.incremental_determinism_detail.as_deref().unwrap();
    assert!(
        detail.contains("incremental extraction differs from a clean extraction"),
        "{detail}"
    );
    assert!(detail.contains("b.txt"), "{detail}");
    let _ = std::fs::remove_dir_all(&tmp);
}

const OPTIONS_ATTRS: &str = "{\"n\": payload[\"options\"].get(\"n\", 7)}";

#[test]
fn extractor_fixture_options_json_is_passed_as_payload_options() {
    let tmp = std::env::temp_dir().join(format!("siv_l2_toy_opts_{}", std::process::id()));
    let fixture = tmp.join("l2/fixtures/small");

    // Without `options.json`, options are `{}`: the extractor falls back to its default (7).
    write_toy_extractor(&tmp, OPTIONS_ATTRS, "1", &expected_widgets(7, 7));
    let report = certify_extractor_package(&tmp).unwrap();
    assert!(report.certified, "{report:#?}");

    let _ = std::fs::remove_dir_all(&tmp);

    // With `options.json`, the fixture is run with those options, also by the incremental
    // determinism check (which would otherwise see n = 7 and differ from the expected 3).
    write_toy_extractor(&tmp, OPTIONS_ATTRS, "1", &expected_widgets(3, 3));
    std::fs::write(fixture.join("options.json"), "{\"n\": 3}").unwrap();
    let report = certify_extractor_package(&tmp).unwrap();
    assert!(
        report.certified,
        "options.json must reach the extractor: {report:#?}"
    );
    assert_eq!(report.incremental_determinism_passed, Some(true));

    // Removing the file changes the output back to the default: the fixture now fails.
    std::fs::remove_file(fixture.join("options.json")).unwrap();
    let report = certify_extractor_package(&tmp).unwrap();
    assert!(!report.certified, "{report:#?}");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extractor_fixture_options_json_must_be_a_json_object() {
    let tmp = std::env::temp_dir().join(format!("siv_l2_toy_badopts_{}", std::process::id()));
    write_toy_extractor(&tmp, OPTIONS_ATTRS, "1", &expected_widgets(7, 7));
    let path = tmp.join("l2/fixtures/small/options.json");
    for (content, needle) in [
        ("{not json", "not valid JSON"),
        ("", "not valid JSON"),
        ("[1, 2]", "expected a JSON object, found an array"),
        ("\"fast\"", "expected a JSON object, found a string"),
        ("null", "expected a JSON object, found null"),
        ("3", "expected a JSON object, found a number"),
    ] {
        std::fs::write(&path, content).unwrap();
        let err = certify_extractor_package(&tmp).unwrap_err().to_string();
        assert!(err.contains("options.json"), "{content}: {err}");
        assert!(err.contains("small"), "{content}: {err}");
        assert!(err.contains(needle), "{content}: {err}");
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extractor_determinism_never_touches_the_original_fixture() {
    fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(root, &p, out);
                } else {
                    out.insert(
                        p.strip_prefix(root).unwrap().to_string_lossy().into_owned(),
                        std::fs::read(&p).unwrap(),
                    );
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(dir, dir, &mut out);
        out
    }
    let ext = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/golden-set/extractors/topology-json-extractor");
    let before = snapshot(&ext);
    let report = certify_extractor_package(&ext).unwrap();
    assert!(report.certified, "{report:#?}");
    assert_eq!(report.incremental_determinism_passed, Some(true));
    assert_eq!(
        snapshot(&ext),
        before,
        "certification must work on a scratch copy"
    );
}

#[test]
fn backend_referencing_unknown_rule_fails_certification() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_unknown_rule_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let backend_dir = tmp.join("backends/orphan");
    std::fs::create_dir_all(tmp.join("rules")).unwrap();
    std::fs::create_dir_all(&backend_dir).unwrap();
    for rel in ["siv.ruleset.toml", "metamodel.siv", "rules/ordered.siv"] {
        std::fs::copy(pkg_path("timeout-chain").join(rel), tmp.join(rel)).unwrap();
    }
    std::fs::write(
        backend_dir.join("check.py"),
        "import json\nprint(json.dumps({'kind': 'done', 'status': 'pass'}))\n",
    )
    .unwrap();
    std::fs::write(
        backend_dir.join("backend.toml"),
        "id = \"orphan-backend\"\nrule = \"timeout_chain.does_not_exist\"\nkind = \"formal\"\nregime = \"exact_static\"\ncommand = [\"python3\", \"check.py\"]\ntimeout_ms = 5000\n",
    )
    .unwrap();

    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
    assert!(!report.certified, "{report:#?}");
    let b = report
        .backends
        .iter()
        .find(|b| b.backend_id == "orphan-backend")
        .expect("orphan backend summary");
    assert!(!b.certified, "{b:#?}");
    assert_eq!(b.tier, L2Tier::Uncertified);
    assert_eq!(b.technical_errors, 1);
    assert!(b.artifact_key.is_none());
    assert!(
        b.discrepancies
            .iter()
            .any(|d| d.detail.contains("does_not_exist") && d.detail.contains("does not exist")),
        "{b:#?}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

fn write_multi_opaque_package(
    dir: &Path,
    backend_a_py: &str,
    backend_b_py: &str,
    scenarios: &[(&str, &str)],
) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("rules")).unwrap();
    std::fs::create_dir_all(dir.join("backends/op_a")).unwrap();
    std::fs::create_dir_all(dir.join("backends/op_b")).unwrap();
    std::fs::write(
        dir.join("siv.ruleset.toml"),
        "[package]\nname = \"multi-opaque\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/a.siv\", \"rules/b.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("metamodel.siv"),
        "metamodel M { entity Item { a: Int b: Int } }\n",
    )
    .unwrap();
    for (file, name) in [("a", "m.op_a"), ("b", "m.op_b")] {
        std::fs::write(
            dir.join(format!("rules/{file}.siv")),
            format!("opaque rule {name} on M {{\n  summary \"{name}\"\n  reason \"custom\"\n  docs \"d.md\"\n}}\n"),
        )
        .unwrap();
    }
    for (name, body) in scenarios {
        let bucket_dir = dir.join("l2/scenarios");
        std::fs::create_dir_all(&bucket_dir).unwrap();
        std::fs::write(bucket_dir.join(format!("{name}.siv")), body).unwrap();
    }
    for (sub, id, rule, src) in [
        ("op_a", "checker-a", "m.op_a", backend_a_py),
        ("op_b", "checker-b", "m.op_b", backend_b_py),
    ] {
        let bd = dir.join("backends").join(sub);
        std::fs::write(
            bd.join("backend.toml"),
            format!(
                "id = \"{id}\"\nrule = \"{rule}\"\nkind = \"formal\"\nregime = \"exact_static\"\ncommand = [\"python3\", \"check.py\"]\ntimeout_ms = 5000\n"
            ),
        )
        .unwrap();
        std::fs::write(bd.join("check.py"), src).unwrap();
    }
}

fn opaque_field_checker_py(field: &str) -> String {
    format!(
        r#"import json, sys
data = json.load(sys.stdin)
failed = False
for e in data["entities"]:
    v = e["attrs"].get("{field}")
    if v is not None and v <= 0:
        failed = True
        print(json.dumps({{"kind": "finding", "entity_id": e["id"], "message": "{field} <= 0"}}))
print(json.dumps({{"kind": "done", "status": "fail" if failed else "pass"}}))
"#
    )
}

#[test]
fn multi_opaque_package_requires_independent_passing_and_failing_scenarios() {
    if !require_z3() {
        return;
    }
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let check_a = opaque_field_checker_py("a");
    let check_b = opaque_field_checker_py("b");

    // 1. Both opaque rules have catching negative scenarios + positive scenario -> certifies!
    let tmp = std::env::temp_dir().join(format!("siv_l2_multi_op_ok_{}", std::process::id()));
    write_multi_opaque_package(
        &tmp,
        &check_a,
        &check_b,
        &[
            (
                "ok",
                "scenario ok on M expect pass {\n  Item x { a: 1, b: 1 }\n}\n",
            ),
            (
                "bad_a",
                "scenario bad_a on M expect { m.op_a: fail } {\n  Item x { a: -1, b: 1 }\n}\n",
            ),
            (
                "bad_b",
                "scenario bad_b on M expect { m.op_b: fail } {\n  Item x { a: 1, b: -1 }\n}\n",
            ),
        ],
    );
    let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
    assert!(report.certified, "{report:#?}");
    assert!(report.scenarios.iter().all(|s| s.passed), "{report:#?}");
    for b in &report.backends {
        assert!(b.certified, "{b:#?}");
        assert_eq!(b.tier, L2Tier::Empirical, "{b:#?}");
        assert!(b.artifact_key.is_some(), "{b:#?}");
    }
    let _ = std::fs::remove_dir_all(&tmp);

    // 2. Neither opaque backend catches `bad_a` -> fails (actual Pass != expected Fail).
    let tmp_uncaught =
        std::env::temp_dir().join(format!("siv_l2_multi_op_uncaught_{}", std::process::id()));
    write_multi_opaque_package(
        &tmp_uncaught,
        ALWAYS_PASS_PY,
        ALWAYS_PASS_PY,
        &[(
            "bad_a",
            "scenario bad_a on M expect { m.op_a: fail } {\n  Item x { a: -1, b: 1 }\n}\n",
        )],
    );
    let report = certify_ruleset_package(&tmp_uncaught, &cfg, 0).unwrap();
    assert!(!report.certified, "{report:#?}");
    assert_eq!(report.scenarios[0].actual, VerdictStatus::Pass);
    assert!(!report.scenarios[0].passed);
    let _ = std::fs::remove_dir_all(&tmp_uncaught);

    // 3. Only `op_a` has evidence. Unlisted passes cannot certify `op_b`.
    let tmp_partial =
        std::env::temp_dir().join(format!("siv_l2_multi_op_partial_{}", std::process::id()));
    write_multi_opaque_package(
        &tmp_partial,
        &check_a,
        ALWAYS_PASS_PY,
        &[
            (
                "ok_a",
                "scenario ok_a on M expect { m.op_a: pass } { Item x { a: 1, b: 1 } }",
            ),
            (
                "bad_a",
                "scenario bad_a on M expect { m.op_a: fail } {\n  Item x { a: -1, b: 1 }\n}\n",
            ),
        ],
    );
    let report = certify_ruleset_package(&tmp_partial, &cfg, 0).unwrap();
    assert!(!report.certified, "{report:#?}");
    let b_a = report
        .backends
        .iter()
        .find(|b| b.backend_id == "checker-a")
        .unwrap();
    let b_b = report
        .backends
        .iter()
        .find(|b| b.backend_id == "checker-b")
        .unwrap();
    assert!(b_a.certified, "{b_a:#?}");
    assert!(!b_b.certified, "{b_b:#?}");
    assert_eq!(b_b.scenarios_run, 0, "{b_b:#?}");
    let _ = std::fs::remove_dir_all(&tmp_partial);
}

#[test]
fn synth_preserves_sibling_memberships_and_their_relations_without_duplicating_slots() {
    use siv_lang::parse_file;
    use siv_solver::SynthesisModel;
    use siv_solver::smt::in_sym;

    let src = r#"
metamodel M {
  entity Node { x: Int }
  subset AParent of Node
  subset ZChild of AParent
  subset ASibling of Node
  subset BParent of Node
  subset BChild of BParent
  relation ASibling.links(BChild)
}
"#;
    let file = parse_file("subsets.siv", src).expect("parse subsets");
    let env = siv_lang::typecheck_files(&[file]).expect("typecheck subsets");
    let model = MergedModel {
        env,
        rules: Vec::new(),
        bound_classes: Vec::new(),
        bound_relations: Vec::new(),
        exceptions: Vec::new(),
        inactive_exceptions: Vec::new(),
        opaque_rules: Vec::new(),
    };

    // Parent comes alphabetically before child (`M.AParent` < `M.ZChild`).
    let mut assignments = BTreeMap::new();
    for ty in ["M.Node", "M.AParent", "M.ZChild"] {
        assignments.insert(in_sym(ty, 0), "true".to_string());
    }
    let facts = z3_model_to_facts(&model, 1, &SynthesisModel { assignments }).records;
    assert_eq!(facts.len(), 1, "{facts:#?}");
    assert!(
        matches!(&facts[0], FactRecord::Entity { fact_type, .. } if fact_type == "M.ZChild"),
        "expected deepest child M.ZChild, got {facts:#?}"
    );

    // Overlapping sibling (`M.ASibling`, depth 1) vs deeper branch (`M.BParent` -> `M.BChild`, depth 2).
    let mut assignments = BTreeMap::new();
    for ty in ["M.Node", "M.ASibling", "M.BParent", "M.BChild"] {
        assignments.insert(in_sym(ty, 0), "true".to_string());
    }
    // A second slot has just the deeper branch. Membership must not leak
    // across slots, and the edge requires the shallower type on slot zero.
    for ty in ["M.Node", "M.BParent", "M.BChild"] {
        assignments.insert(in_sym(ty, 1), "true".to_string());
    }
    assignments.insert(
        siv_solver::smt::rel_sym("M.ASibling.links", &[0, 1]),
        "true".into(),
    );
    let decoded = z3_model_to_facts(&model, 2, &SynthesisModel { assignments });
    assert_eq!(decoded.records.len(), 3);
    let mut store = siv_store::FactStore::open_in_memory().unwrap();
    store
        .replace_scope_facts("l2", "0", "world", "h", &decoded.records)
        .unwrap();
    let projection =
        siv_runner::project_binder_to_sqlite(&mut store, &model.env, &decoded.binder).unwrap();
    assert!(projection.data_quality_errors.is_empty());
    let members: Vec<(String, i64)> = store.connection()
        .prepare("SELECT canonical_type, count(*) FROM mm_members GROUP BY canonical_type ORDER BY canonical_type")
        .unwrap().query_map([], |row| Ok((row.get(0)?,row.get(1)?))).unwrap().collect::<Result<_,_>>().unwrap();
    assert_eq!(
        members,
        vec![
            ("M.ASibling".into(), 1),
            ("M.BChild".into(), 2),
            ("M.BParent".into(), 2),
            ("M.Node".into(), 2)
        ]
    );
    let count: i64 = store.connection().query_row("SELECT count(*) FROM mm_rels WHERE canonical_rel = 'M.ASibling.links' AND from_id != to_id", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 1);
}

#[test]
fn tier1_expected_failure_cannot_hide_overflow_in_any_rule_order() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_order_{}", std::process::id()));
    write_two_rule_package(&tmp, POSITIVE_V_PY);
    std::fs::remove_dir_all(tmp.join("backends")).unwrap();
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    std::fs::remove_file(tmp.join("l2/scenarios/only_w_bad.siv")).unwrap();
    let predicates = ["i.v > 0", "i.w > 0", "i.w + 1 > 0"];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let mut rules = String::new();
        for (index, predicate) in order.iter().enumerate() {
            rules.push_str(&format!(
                r#"rule m.r{index} on M {{ summary "check" docs "d.md" invariant {{ for i: Item assert {} }} }}
"#, predicates[*predicate]));
        }
        std::fs::write(tmp.join("rules/v.siv"), rules).unwrap();
        std::fs::write(tmp.join("rules/w.siv"), "").unwrap();
        let path = tmp.join("l2/scenarios/only_v_bad.siv");
        let v_rule = order.iter().position(|&index| index == 0).unwrap();
        let write_case = |w: i64| {
            std::fs::write(
                &path,
                format!("scenario boundary on M expect {{ m.r{v_rule}: fail }} {{ Item x {{ v: -1, w: {w} }} }}"),
            )
            .unwrap()
        };
        write_case(i64::MAX);
        let result = certify_ruleset_package(&tmp, &cfg, 0);
        assert!(
            matches!(
                result,
                Err(siv_l2::L2Error::Runner(
                    siv_runner::RunnerError::IntegerOverflow(_)
                ))
            ),
            "{order:?}: {result:?}"
        );
        // Same violation, representable addition.
        write_case(i64::MAX - 1);
        let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
        assert!(
            report.scenarios.iter().all(|s| s.passed),
            "{order:?}: {report:?}"
        );
    }
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn tier1_declarative_failure_does_not_mask_an_opaque_crash_or_grant_credit() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_mixed_{}", std::process::id()));
    write_multi_opaque_package(
        &tmp,
        "raise RuntimeError('broken')",
        ALWAYS_PASS_PY,
        &[(
            "bad",
            "scenario bad on M expect { m.b: fail } { Item x { a: -1, b: 1 } }",
        )],
    );
    std::fs::remove_dir_all(tmp.join("backends/op_b")).unwrap();
    std::fs::write(
        tmp.join("rules/b.siv"),
        r#"rule m.b on M { summary "b" docs "d.md" invariant { for i: Item assert i.a > 0 } }"#,
    )
    .unwrap();
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
    assert!(!report.certified);
    assert_eq!(report.scenarios[0].actual, VerdictStatus::Error);
    let backend = report
        .backends
        .iter()
        .find(|b| b.backend_id == "checker-a")
        .unwrap();
    assert_eq!(backend.technical_errors, 1);
    std::fs::write(
        tmp.join("backends/op_a/check.py"),
        opaque_field_checker_py("a"),
    )
    .unwrap();
    let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
    let backend = report
        .backends
        .iter()
        .find(|b| b.backend_id == "checker-a")
        .unwrap();
    // An unlisted opaque failure cannot hide behind the named declarative one.
    assert_eq!(backend.scenarios_failed, 1);
    assert!(!report.scenarios[0].passed);
    assert!(!backend.certified);
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn prohibition_certifies_absence_and_detects_matching_subjects_in_sql_and_smt() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_prohibition_{}", std::process::id()));
    write_two_rule_package(&tmp, POSITIVE_V_PY);
    std::fs::remove_dir_all(tmp.join("backends")).unwrap();
    std::fs::write(tmp.join("rules/w.siv"), "").unwrap();
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    for (file, v, w) in [("only_v_bad", -1, 1), ("only_w_bad", 1, -1)] {
        std::fs::write(tmp.join(format!("l2/scenarios/{file}.siv")),
            format!("scenario {file} on M expect {{ m.invalid: fail }} {{ Item a {{ v: {v}, w: {w} }} }}")).unwrap();
    }
    for (guard, passing) in [
        ("", ""),
        ("when i.v < 0 or i.w < 0", "Item a { v: 1, w: 1 }"),
    ] {
        std::fs::write(tmp.join("rules/v.siv"),format!(
            r#"prohibition rule m.invalid on M {{ summary "invalid" docs "d" invariant {{ for i: Item {guard} }} }}"#)).unwrap();
        std::fs::write(
            tmp.join("l2/scenarios/ok.siv"),
            format!("scenario ok on M expect pass {{ {passing} }}"),
        )
        .unwrap();
        let report = certify_ruleset_package(&tmp, &cfg, 3).unwrap();
        assert!(report.certified, "{report:#?}");
        assert_eq!(report.scenarios.len(), 3);
        let row = &report.backends[0];
        assert!(row.positive_worlds_tested > 0, "{row:#?}");
        assert_eq!(row.positive_worlds_exercising_guard, 0);
        assert!(row.negative_worlds_tested > 0, "{row:#?}");
    }
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn executable_backend_without_comparisons_is_uncertified() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_empty_{}", std::process::id()));
    write_two_rule_package(&tmp, ALWAYS_PASS_PY);
    std::fs::remove_dir_all(tmp.join("l2")).unwrap();
    let report = certify_ruleset_package(
        &tmp,
        &SolverConfig {
            scope: 2,
            ..Default::default()
        },
        0,
    )
    .unwrap();
    let backend = report
        .backends
        .iter()
        .find(|b| b.backend_id == "v-checker")
        .unwrap();
    assert_eq!(backend.tier, L2Tier::Uncertified);
    assert!(!backend.certified && !report.certified);
    assert!(backend.artifact_key.is_none());
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn extractor_certification_checks_suite_coverage_and_replay_locations() {
    use std::fs;
    let tmp = std::env::temp_dir().join(format!("siv_l2_suite_{}", std::process::id()));
    write_toy_extractor(&tmp, OPTIONS_ATTRS, "1", &expected_widgets(7, 7));
    let fixtures = tmp.join("l2/fixtures");
    fs::rename(fixtures.join("small"), fixtures.join("widgets")).unwrap();
    let empty = fixtures.join("empty");
    fs::create_dir_all(empty.join("input")).unwrap();
    fs::write(empty.join("input/ignored.py"), "").unwrap();
    fs::write(empty.join("expected.facts.jsonl"), "").unwrap();

    fs::write(tmp.join("schema.siv"), "metamodel Demo { entity Widget { n: Int } entity Link {} entity External {} relation Link.points_to(External) }").unwrap();
    let manifest = tmp.join("siv.extractor.toml");
    let contents = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        format!("{contents}\nreference_types = [\"Demo.External\"]\n"),
    )
    .unwrap();
    let report = certify_extractor_package(&tmp).unwrap();
    assert!(!report.certified && report.fixtures.iter().all(|f| f.passed));
    assert_eq!(
        report.coverage_gaps,
        [
            "no matching fixture demonstrates entity type 'Demo.Link'",
            "no matching fixture demonstrates relation 'Demo.Link.points_to'",
        ]
    );

    // An independent fixture supplies the missing evidence. The target entity
    // belongs to another producer and its absence here must not block certification.
    let links = fixtures.join("links");
    fs::create_dir_all(links.join("input")).unwrap();
    fs::write(links.join("input/link.txt"), "external").unwrap();
    let facts = r#"{"kind":"entity","id":"l","type":"Demo.Link","source_file":"link.txt","line":1}
{"kind":"relation","name":"Link.points_to","from":"l","to":"ext","source_file":"link.txt","line":2}"#;
    let script = tmp.join("src/extract.py");
    let contents = fs::read_to_string(&script).unwrap();
    fs::write(&script, contents.replace("    size =", &format!("    if name == 'link.txt':\n        print('''{facts}''')\n        continue\n    size ="))).unwrap();
    let canonical = facts.replace("Link.points_to", "Demo.Link.points_to");
    let expected = links.join("expected.facts.jsonl");
    fs::write(&expected, &canonical).unwrap();
    let report = certify_extractor_package(&tmp).unwrap();
    assert!(report.certified, "{report:#?}");
    assert_eq!(report.selected_files, 3);
    assert_eq!(
        report
            .fixtures
            .iter()
            .map(|f| f.size.as_str())
            .collect::<Vec<_>>(),
        ["empty", "links", "widgets"]
    );
    assert!(
        siv_l2::replay_extractor_fixtures(&tmp, &tmp, None)
            .unwrap()
            .expected_matches["links"]
    );

    fs::write(&expected, canonical.replace("\"line\":2", "\"line\":99")).unwrap();
    let report = certify_extractor_package(&tmp).unwrap();
    assert!(!report.certified);
    let detail = &report.fixtures[1].detail;
    assert!(
        detail.contains("Demo.Link.points_to")
            && detail.contains("link.txt:99")
            && detail.contains("link.txt:2"),
        "{detail}"
    );
    assert!(
        !siv_l2::replay_extractor_fixtures(&tmp, &tmp, None)
            .unwrap()
            .expected_matches["links"]
    );
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn empty_flat_fixture_metadata_cannot_satisfy_selection() {
    use std::fs;
    let tmp = std::env::temp_dir().join(format!("siv_l2_empty_suite_{}", std::process::id()));
    write_toy_extractor(&tmp, OPTIONS_ATTRS, "1", "");
    let fixture = tmp.join("l2/fixtures/small");
    fs::remove_dir_all(fixture.join("input")).unwrap();
    fs::write(fixture.join("options.json"), "{}").unwrap();
    fs::write(tmp.join("src/extract.py"), "print('')").unwrap();
    let manifest = tmp.join("siv.extractor.toml");
    let contents = fs::read_to_string(&manifest)
        .unwrap()
        .replace("**/*.txt", "**/*");
    for scope in ["per_target", "per_file"] {
        fs::write(&manifest, contents.replace("per_file", scope)).unwrap();
        let report = certify_extractor_package(&tmp).unwrap();
        assert!(
            !report.certified && report.fixtures[0].passed,
            "{report:#?}"
        );
        assert_eq!(report.selected_files, 0);
        assert!(report.coverage_gaps[0].contains("no input files matched"));
        assert_eq!(report.incremental_determinism_passed, None);
    }
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn repeated_entity_in_different_file_scopes_fails_even_when_identical() {
    use std::fs;
    let tmp = std::env::temp_dir().join(format!("siv_l2_dup_suite_{}", std::process::id()));
    let fact = r#"{"kind":"entity","id":"same","type":"Demo.Widget","attrs":{"n":1}}"#;
    write_toy_extractor(&tmp, OPTIONS_ATTRS, "1", fact);
    for script in [
        format!(
            "import json\nfor _ in range(2): print(json.dumps(dict({fact}, source_file='a.txt')))"
        ),
        format!(
            "import json\nfor path in ['a.txt','b.txt']:\n    print(json.dumps(dict({fact}, source_file=path)))"
        ),
    ] {
        fs::write(tmp.join("src/extract.py"), script).unwrap();
        let report = certify_extractor_package(&tmp).unwrap();
        assert!(!report.certified);
        let fixture = &report.fixtures[0];
        assert!(
            !fixture.passed && fixture.detail.contains("duplicate entity ID 'same'"),
            "{fixture:?}"
        );
        let replay = siv_l2::governance::replay_extractor_fixtures(&tmp, &tmp, None).unwrap();
        assert!(!replay.expected_matches["small"]);
        assert!(!replay.fixtures["small"].is_empty());
    }
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn certification_warns_only_about_missing_local_rule_docs() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_docs_{}", std::process::id()));
    write_two_rule_package(&tmp, POSITIVE_V_PY);
    for (name, docs) in [
        ("v", "./docs/v.md#rule"),
        ("w", "https://example.invalid/remote.md"),
    ] {
        let path = tmp.join(format!("rules/{name}.siv"));
        std::fs::write(
            &path,
            std::fs::read_to_string(&path)
                .unwrap()
                .replace("d.md", docs),
        )
        .unwrap();
    }
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
    assert!(report.certified, "{report:#?}");
    assert_eq!(report.warnings.len(), 1);
    assert!(
        report.warnings[0].contains("m.v_positive") && report.warnings[0].contains("./docs/v.md")
    );
    std::fs::create_dir(tmp.join("docs")).unwrap();
    std::fs::write(tmp.join("docs/v.md"), "# Rule").unwrap();
    let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
    assert!(report.warnings.is_empty() && report.certified);
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn shared_scenarios_require_the_named_witnesses_and_reject_collateral_failures() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_shared_{}", std::process::id()));
    write_two_rule_package(&tmp, ALWAYS_PASS_PY);
    std::fs::remove_dir_all(tmp.join("backends")).unwrap();
    std::fs::remove_dir_all(tmp.join("l2")).unwrap();
    std::fs::create_dir_all(tmp.join("l2/scenarios")).unwrap();
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let run = |body: &str| {
        std::fs::write(tmp.join("l2/scenarios/shared.siv"), body).unwrap();
        certify_ruleset_package(&tmp, &cfg, 0).unwrap()
    };
    let shared = r#"
        scenario mixed on M expect { m.v_positive: fail, m.w_positive: pass } { Item x { v: -1, w: 1 } }
        scenario both on M expect { m.w_positive: fail, m.v_positive: fail } { Item x { v: -1, w: -1 } }
        scenario one on M expect { m.w_positive: fail } { Item x { v: 1, w: -1 } }
        scenario ok on M expect pass { Item x { v: 1, w: 1 } }
    "#;
    let report = run(shared);
    assert!(report.certified, "{report:#?}");
    assert_eq!(report.scenarios.len(), 4);
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(
        json["scenarios"][0]["expected_rules"]["m.v_positive"],
        serde_json::json!(VerdictStatus::Fail)
    );
    let b = report
        .backends
        .iter()
        .find(|b| b.rule == "m.v_positive")
        .unwrap();
    assert_eq!((b.scenarios_run, b.scenarios_skipped), (3, 1));

    // The aggregate verdict still matches in every variant. Changing which rule fires,
    // dropping an expected failure, and an unexpected extra violation must all block.
    for case in [
        "scenario wrong on M expect { m.v_positive: fail, m.w_positive: pass } { Item x { v: 1, w: -1 } }",
        "scenario missed on M expect { m.v_positive: fail, m.w_positive: fail } { Item x { v: 1, w: -1 } }",
        "scenario extra on M expect { m.v_positive: fail } { Item x { v: -1, w: -1 } }",
    ] {
        let report = run(case);
        let outcome = &report.scenarios[0];
        assert_eq!(outcome.expected, outcome.actual.to_string());
        assert!(!outcome.passed && !report.certified, "{report:#?}");
        let replay = siv_l2::replay_ruleset_scenarios(&tmp, &tmp).unwrap();
        assert!(!replay.scenarios[0].passed, "{replay:#?}");
    }
    let report =
        run("scenario partial on M expect { m.v_positive: fail } { Item x { v: -1, w: 1 } }");
    assert!(report.scenarios[0].passed);
    let missing = report
        .backends
        .iter()
        .find(|b| b.rule == "m.w_positive")
        .unwrap();
    assert_eq!((missing.scenarios_run, missing.scenarios_skipped), (0, 1));
    assert!(!missing.certified && !report.certified);
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn shared_opaque_rules_need_independent_expectations_and_errors_always_block() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_shared_opaque_{}", std::process::id()));
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let checker_a = opaque_field_checker_py("a");
    let checker_b = opaque_field_checker_py("b");
    let run = |b: &str, expect: &str| {
        let scenario =
            format!("scenario bad on M expect {{ {expect} }} {{ Item x {{ a: -1, b: -1 }} }}");
        write_multi_opaque_package(
            &tmp,
            &checker_a,
            b,
            &[
                ("bad", &scenario),
                (
                    "ok",
                    "scenario ok on M expect pass { Item x { a: 1, b: 1 } }",
                ),
            ],
        );
        certify_ruleset_package(&tmp, &cfg, 0).unwrap()
    };
    let both = "m.op_a: fail, m.op_b: fail";
    let valid = run(&checker_b, both);
    assert!(valid.certified, "{valid:#?}");
    assert!(valid.backends.iter().all(|b| b.scenarios_run == 2));
    let missing = run(ALWAYS_PASS_PY, both);
    assert!(!missing.certified && !missing.scenarios[0].passed);
    let extra = run(&checker_b, "m.op_a: fail");
    assert!(!extra.certified && !extra.scenarios[0].passed);
    let broken = run("raise RuntimeError('broken')", "m.op_a: fail");
    assert!(!broken.certified);
    assert_eq!(broken.scenarios[0].actual, VerdictStatus::Error);
    assert!(broken.backends.iter().all(|b| b.artifact_key.is_none()));
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn shared_suite_requires_an_exercised_pass_only_for_ordinary_subject_rules() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_coverage_{}", std::process::id()));
    write_two_rule_package(&tmp, ALWAYS_PASS_PY);
    std::fs::remove_dir_all(tmp.join("backends")).unwrap();
    std::fs::remove_dir_all(tmp.join("l2")).unwrap();
    std::fs::create_dir_all(tmp.join("l2/scenarios")).unwrap();
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    // Generated worlds cannot substitute for an absent or empty author suite.
    for empty_directory in [true, false] {
        if !empty_directory {
            std::fs::remove_dir_all(tmp.join("l2")).unwrap();
        }
        let report = certify_ruleset_package(&tmp, &cfg, 1).unwrap();
        assert!(!report.certified);
        assert!(
            report
                .backends
                .iter()
                .all(|b| !b.certified && b.positive_worlds_tested > 0)
        );
        assert!(
            report
                .missing_expectations
                .iter()
                .any(|m| m.contains("no applicable"))
        );
    }
    std::fs::create_dir_all(tmp.join("l2/scenarios")).unwrap();
    let path = tmp.join("l2/scenarios/shared.siv");
    let both = r#"
      scenario absent on M expect pass {}
      scenario both on M expect { m.v_positive: fail, m.w_positive: fail } { Item i { v: -2, w: -1 } }
    "#;
    std::fs::write(&path, both).unwrap();
    let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
    assert!(!report.certified);
    assert_eq!(report.missing_expectations.len(), 2);
    assert!(
        report
            .missing_expectations
            .iter()
            .all(|m| m.contains("subject"))
    );
    std::fs::write(tmp.join("rules/v.siv"), r#"prohibition rule m.v_positive on M { summary "ban" docs "v.md" invariant { for x: Item when x.v < 0 } }"#).unwrap();
    std::fs::write(tmp.join("rules/w.siv"), r#"rule m.w_positive on M { summary "count" docs "w.md" invariant { assert count(x: Item where x.w < 0) == 0 } }"#).unwrap();
    let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
    assert!(report.certified, "{report:#?}");
    std::fs::write(&path, "scenario empty on M expect pass {}").unwrap();
    let report = certify_ruleset_package(&tmp, &cfg, 0).unwrap();
    assert!(!report.certified);
    assert_eq!(report.missing_expectations.len(), 2);
    assert!(
        report
            .missing_expectations
            .iter()
            .all(|m| m.ends_with("needs a FAIL"))
    );
    std::fs::write(&path, "scenario ambiguous on M expect fail {}").unwrap();
    let error = certify_ruleset_package(&tmp, &cfg, 0).unwrap_err();
    assert!(
        error.to_string().contains("name the failing rules"),
        "{error}"
    );
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn governance_replays_surviving_rules_after_removing_a_named_rule() {
    use siv_l2::{
        ReplayCompatibility, compare_ruleset_replays_with_active, replay_ruleset_scenarios,
    };
    use std::collections::BTreeSet;

    let root = std::env::temp_dir().join(format!("siv_surviving_{}", std::process::id()));
    let original = root.join("original");
    let candidate = root.join("candidate");
    for dir in [&original, &candidate] {
        write_two_rule_package(dir, ALWAYS_PASS_PY);
        std::fs::remove_dir_all(dir.join("backends")).unwrap();
        std::fs::remove_dir_all(dir.join("l2")).unwrap();
    }
    std::fs::create_dir_all(original.join("l2/scenarios")).unwrap();
    let suite = original.join("l2/scenarios/shared.siv");
    let cases = r#"
        scenario both on M expect { m.v_positive: fail, m.w_positive: fail } { Item x { v: -1, w: -1 } }
        scenario only_w on M expect { m.w_positive: fail } { Item x { v: 1, w: -1 } }
    "#;
    std::fs::write(&suite, cases).unwrap();
    std::fs::write(candidate.join("rules/w.siv"), "").unwrap();
    let before = replay_ruleset_scenarios(&original, &original).unwrap();
    let after = replay_ruleset_scenarios(&original, &candidate).unwrap();
    assert_eq!(after.compatibility, ReplayCompatibility::Compatible);
    assert_eq!(after.scenarios.len(), 2);
    assert!(
        after
            .scenarios
            .iter()
            .all(|s| s.passed && s.evidence.len() == 1)
    );
    assert_eq!(after.scenarios[1].expected, VerdictStatus::Pass);
    assert_eq!(after.scenarios[1].evidence[0].expected, None);

    let active = BTreeSet::from([("m.v_positive".into(), "declarative".into())]);
    let delta = compare_ruleset_replays_with_active(&before, &after, Some(&active));
    assert!(!delta.inconclusive);
    let surviving = delta
        .scenarios
        .iter()
        .find(|s| s.identity == "both" && s.rule == "m.v_positive")
        .unwrap();
    assert!(surviving.original_failed);
    assert_eq!(surviving.candidate_status, Some(VerdictStatus::Fail));
    assert!(surviving.lost_fingerprints.is_empty());

    // Broken facts still report a genuinely incompatible metamodel.
    std::fs::write(
        candidate.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }",
    )
    .unwrap();
    let incompatible = replay_ruleset_scenarios(&original, &candidate).unwrap();
    assert_eq!(
        incompatible.compatibility,
        ReplayCompatibility::IncompatibleMetamodel
    );

    // Original spelling errors must never become silently ignored expectations.
    std::fs::write(&suite, cases.replace("m.w_positive", "m.typo")).unwrap();
    let error = replay_ruleset_scenarios(&original, &candidate).unwrap_err();
    assert!(
        error.to_string().contains("unknown rule 'm.typo'"),
        "{error}"
    );
    std::fs::remove_dir_all(root).unwrap();
}
