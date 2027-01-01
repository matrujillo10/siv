//! `stdlib/rulesets/code` (starter architecture rules over `siv-extract-scip`) through the real
//! host: L2 certification of the extractor and of the ruleset, and `stdlib/examples/code`, a
//! layered Python service with a real scip-python index and intentional violations, run end to
//! end (exact findings, exit codes, monotonic baseline, SARIF). The extractor binary is resolved
//! on `PATH` exactly as a user's `siv.extractor.toml` `command` is.

mod common;

use common::assert_valid_sarif;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn siv_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siv"))
}

fn stdlib() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../stdlib")
        .canonicalize()
        .unwrap()
}

/// Directory holding `siv-extract-scip`: next to `siv` in the target directory. `cargo test
/// --workspace` builds it; running only `-p siv-cli` does not, so build it then.
fn extractor_dir() -> PathBuf {
    let dir = siv_bin().parent().unwrap().to_path_buf();
    if !dir.join("siv-extract-scip").is_file() {
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(["build", "--locked", "-p", "siv-extract-scip"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("failed to run cargo build -p siv-extract-scip");
        assert!(status.success(), "cannot build siv-extract-scip");
    }
    assert!(
        dir.join("siv-extract-scip").is_file(),
        "siv-extract-scip not found in {}",
        dir.display()
    );
    dir
}

fn path_with(dir: &Path) -> std::ffi::OsString {
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).unwrap()
}

fn require_z3() {
    if std::env::var("SIV_SKIP_Z3").as_deref() == Ok("1") {
        panic!("SIV_SKIP_Z3=1: this test certifies a ruleset and needs z3");
    }
    let available = Command::new("z3")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(
        available,
        "z3 binary not found in PATH (install z3 to run solver tests)"
    );
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if name == ".siv" || name == "target" || name == "__pycache__" {
            continue;
        }
        let target = to.join(&name);
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            fs::copy(e.path(), target).unwrap();
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("siv_stdlib_code_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn certify(package: &str, tag: &str) -> String {
    // Certification writes scratch data: run it on a copy, never inside the repository.
    let tmp = scratch(tag);
    let pkg = tmp.join("pkg");
    copy_dir(&stdlib().join(package), &pkg);
    let out = Command::new(siv_bin())
        .args(["certify", pkg.to_str().unwrap()])
        .env("PATH", path_with(&extractor_dir()))
        .output()
        .expect("failed to execute siv certify");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("L2 CERTIFIED"), "{stdout}");
    let _ = fs::remove_dir_all(&tmp);
    stdout
}

#[test]
fn the_scip_extractor_package_is_l2_certified() {
    let stdout = certify("scip", "l2_extractor");
    for size in ["small", "medium", "large"] {
        assert!(
            stdout.contains(&format!("[fixture PASS] {size}")),
            "{stdout}"
        );
    }
}

#[test]
fn the_code_ruleset_is_l2_certified_with_positive_and_negative_scenarios() {
    require_z3();
    let stdout = certify("rulesets/code", "l2_ruleset");
    for rule in [
        "arch.layer_isolation",
        "arch.layer_calls",
        "arch.no_import_cycles",
        "arch.forbidden_external_imports",
        "arch.ports_have_implementations",
    ] {
        assert!(
            stdout.contains(&format!(
                "[backend PASS] declarative:{rule} (rule={rule}, tier=declarative_exact"
            )),
            "{rule}: {stdout}"
        );
    }
    assert!(stdout.contains("[scenario PASS] scenarios/clean_hexagon"));
    assert!(stdout.contains("[scenario PASS] scenarios/import_cycle"));
}

/// A project tree laid out like the repository's `stdlib/`, so the example's relative
/// `path = "../../../rulesets/code"` dependencies resolve. Returns the project root.
fn example_project(tag: &str) -> (PathBuf, PathBuf) {
    let tmp = scratch(tag);
    for dir in ["examples/code", "rulesets/code", "presets/code", "scip"] {
        copy_dir(&stdlib().join(dir), &tmp.join("stdlib").join(dir));
    }
    let root = tmp.join("stdlib/examples/code");
    (tmp, root)
}

fn siv(root: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(siv_bin())
        .args(["--project", root.to_str().unwrap()])
        .args(args)
        .env("PATH", path_with(&extractor_dir()))
        .output()
        .expect("failed to execute siv");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn json(stdout: &str) -> Value {
    serde_json::from_str(stdout).unwrap_or_else(|e| panic!("not one JSON document ({e}): {stdout}"))
}

const SRC: &str = "services/orderdesk/orderdesk";

/// `(rule, source_file, line, tuple)` of every finding in `findings_key` of the JSON report.
fn findings(report: &Value, findings_key: &str) -> BTreeSet<(String, String, u64, Vec<String>)> {
    report["verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|v| v[findings_key].as_array().into_iter().flatten())
        .map(|f| {
            (
                f["rule"].as_str().unwrap().to_string(),
                f["source_file"].as_str().unwrap().to_string(),
                f["line"].as_u64().unwrap(),
                f["tuple"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t.as_str().unwrap().to_string())
                    .collect(),
            )
        })
        .collect()
}

/// The six findings of the example, with the documented exception for `legacy_bridge` already
/// applied (it would add one `layer_isolation` and one `layer_calls` finding).
fn expected_findings() -> BTreeSet<(String, String, u64, Vec<String>)> {
    let f = |rule: &str, file: &str, line: u64, tuple: &[&str]| {
        (
            rule.to_string(),
            format!("{SRC}/{file}"),
            line,
            tuple.iter().map(|t| t.to_string()).collect(),
        )
    };
    BTreeSet::from([
        f(
            "arch.layer_isolation",
            "domain/services.py",
            1,
            &[
                "python:orderdesk:orderdesk.domain.services",
                "python:orderdesk:orderdesk.adapters.sql_repo",
            ],
        ),
        f(
            "arch.layer_calls",
            "domain/services.py",
            22,
            &[
                "python:orderdesk:`orderdesk.domain.services`/default_service().",
                "python:orderdesk:`orderdesk.adapters.sql_repo`/make_repository().",
            ],
        ),
        f(
            "arch.no_import_cycles",
            "domain/discounts.py",
            1,
            &["python:orderdesk:orderdesk.domain.discounts"],
        ),
        f(
            "arch.no_import_cycles",
            "domain/pricing.py",
            1,
            &["python:orderdesk:orderdesk.domain.pricing"],
        ),
        f(
            "arch.forbidden_external_imports",
            "domain/services.py",
            1,
            &[
                "python:orderdesk:orderdesk.domain.services",
                "external:python:requests:requests",
            ],
        ),
        f(
            "arch.ports_have_implementations",
            "domain/ports.py",
            20,
            &["python:orderdesk:`orderdesk.domain.ports`/AuditLog#"],
        ),
    ])
}

#[test]
fn the_example_reports_exactly_the_intentional_violations_and_exits_one() {
    let (tmp, root) = example_project("run");
    let (code, stdout, stderr) = siv(
        &root,
        &["--format", "json", "run", "--static", "--invalidate-cache"],
    );
    assert_eq!(code, Some(1), "{stdout}\n{stderr}");
    let report = json(&stdout);
    assert_eq!(report["failed"], 5, "{report:#}");
    assert_eq!(report["passed"], 0);
    assert_eq!(report["errors"], 0);
    assert_eq!(report["no_evidence"], 0);
    assert_eq!(findings(&report, "findings"), expected_findings());

    // Every rule is exact over the facts and the extractor's declared blind spots travel with
    // the report (`calls` over-approximates).
    for v in report["verdicts"].as_array().unwrap() {
        assert_eq!(v["l2_tier"], "declarative_exact", "{v:#}");
        assert_eq!(v["extractors"], serde_json::json!(["siv-extract-scip"]));
    }
    let spots = report["extractors"][0]["blind_spots"].as_array().unwrap();
    assert!(
        spots
            .iter()
            .any(|s| s.as_str().unwrap().contains("over-approximate")),
        "{spots:?}"
    );

    // Both legacy violations remain visible only in the exempted partition.
    assert!(!report["findings"].to_string().contains("legacy_bridge"));
    let exemptions = report["exempted_findings"].as_array().unwrap();
    assert_eq!(exemptions.len(), 2);
    assert!(
        exemptions
            .iter()
            .all(|e| e.to_string().contains("legacy_bridge"))
    );

    // Relations are stored under the extractor's qualified names.
    let (code, stats, stderr) = siv(&root, &["facts", "--stats"]);
    assert_eq!(code, Some(0), "{stderr}");
    for needle in [
        "code.Module: ",
        "code.Namespace: ",
        "code.Function.calls: ",
        "code.Module.imports: ",
        "code.Namespace.contains: ",
        "code.Type.implements: 2",
    ] {
        assert!(stats.contains(needle), "{needle}: {stats}");
    }
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn baseline_freeze_turns_every_finding_into_baselined_and_the_run_passes() {
    let (tmp, root) = example_project("baseline");
    let (code, stdout, stderr) = siv(&root, &["baseline", "freeze"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    for rule in [
        "arch.layer_isolation",
        "arch.layer_calls",
        "arch.no_import_cycles",
        "arch.forbidden_external_imports",
        "arch.ports_have_implementations",
    ] {
        assert!(
            root.join(format!("siv/baselines/{rule}.json")).is_file(),
            "{rule}: {stdout}"
        );
    }
    let (code, stdout, stderr) = siv(&root, &["--format", "json", "run", "--static"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    let report = json(&stdout);
    assert_eq!(report["failed"], 0, "{report:#}");
    assert_eq!(report["baselined"], 5);
    assert_eq!(report["baselined_findings"], 6);
    assert_eq!(report["stale_baseline_entries"], 0);
    assert!(findings(&report, "findings").is_empty());
    assert_eq!(findings(&report, "baselined_findings"), expected_findings());
    for v in report["verdicts"].as_array().unwrap() {
        assert_eq!(v["status"], "BASELINED", "{v:#}");
    }
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn sarif_is_valid_and_carries_every_finding_with_file_line_and_fingerprint() {
    let (tmp, root) = example_project("sarif");
    let (code, stdout, stderr) = siv(
        &root,
        &["--format", "sarif", "run", "--static", "--no-cache"],
    );
    assert_eq!(code, Some(1), "{stdout}\n{stderr}");
    let doc = json(&stdout);
    assert_valid_sarif(&doc);
    let run = &doc["runs"][0];
    let rule_ids: BTreeSet<&str> = run["tool"]["driver"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        rule_ids,
        BTreeSet::from([
            "arch.forbidden_external_imports",
            "arch.layer_calls",
            "arch.layer_isolation",
            "arch.no_import_cycles",
            "arch.ports_have_implementations",
        ])
    );
    let results: BTreeSet<(String, String, u64)> = run["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let loc = &r["locations"][0]["physicalLocation"];
            assert!(
                r["partialFingerprints"]["sivViolation/v2"]
                    .as_str()
                    .unwrap()
                    .starts_with("sha256:")
            );
            (
                r["ruleId"].as_str().unwrap().to_string(),
                loc["artifactLocation"]["uri"].as_str().unwrap().to_string(),
                loc["region"]["startLine"].as_u64().unwrap(),
            )
        })
        .collect();
    let expected: BTreeSet<(String, String, u64)> = expected_findings()
        .into_iter()
        .map(|(rule, file, line, _)| (rule, file, line))
        .collect();
    assert_eq!(results, expected);
    assert_eq!(run["invocations"][0]["exitCode"], 1);

    // After a baseline freeze, baselined findings are omitted from results[] by default (summary
    // counts and a note notification record them), and emitted as accepted/suppressed with
    // `--include-baselined`.
    assert_eq!(siv(&root, &["baseline", "freeze"]).0, Some(0));
    let (code, stdout, stderr) = siv(&root, &["--format", "sarif", "run", "--static"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    let doc = json(&stdout);
    assert_valid_sarif(&doc);
    let run = &doc["runs"][0];
    assert!(run["results"].as_array().unwrap().is_empty(), "{doc:#}");
    let summary = &run["properties"]["siv"]["summary"];
    assert_eq!(summary["baselined"], 5);
    assert_eq!(summary["baselinedFindings"], 6);
    let notes = run["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .unwrap();
    let omitted = notes
        .iter()
        .find(|n| n["properties"]["kind"] == "baselined_omitted")
        .unwrap_or_else(|| panic!("missing baselined_omitted notification: {notes:#?}"));
    assert_eq!(omitted["level"], "note");
    assert_eq!(omitted["properties"]["count"], 6);
    assert!(
        omitted["message"]["text"]
            .as_str()
            .unwrap()
            .contains("--include-baselined"),
        "{omitted:#}"
    );

    let (code, stdout, stderr) = siv(
        &root,
        &[
            "--format",
            "sarif",
            "run",
            "--static",
            "--include-baselined",
        ],
    );
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    let doc = json(&stdout);
    assert_valid_sarif(&doc);
    let results = doc["runs"][0]["results"].as_array().unwrap();
    assert_eq!(results.len(), 6, "{doc:#}");
    for r in results {
        assert_eq!(r["baselineState"], "unchanged", "{r:#}");
        assert_eq!(r["suppressions"][0]["status"], "accepted", "{r:#}");
    }
    let notes = doc["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .unwrap();
    assert!(
        notes
            .iter()
            .all(|n| n["properties"]["kind"] != "baselined_omitted"),
        "{notes:#?}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn a_misspelt_layer_evaluates_nothing_and_reports_zero_subjects() {
    let (tmp, root) = example_project("typo");
    let ruleset = root.join("siv/ruleset.siv");
    let text = fs::read_to_string(&ruleset).unwrap();
    // `layer_isolation`, `layer_calls` and `forbidden_external_imports` name the layer: misspell all.
    let typo = text.replace("layer: \"orderdesk.domain\"", "layer: \"orderdesk.domian\"");
    assert_ne!(typo, text);
    fs::write(&ruleset, typo).unwrap();

    let (code, stdout, stderr) = siv(
        &root,
        &["--format", "json", "run", "--static", "--no-cache"],
    );
    assert_eq!(code, Some(1), "{stderr}");
    let report = json(&stdout);
    let status_of = |report: &Value, rule: &str| -> (String, u64) {
        let v = report["verdicts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["rule"] == rule)
            .unwrap_or_else(|| panic!("no verdict for {rule}"))
            .clone();
        (
            v["status"].as_str().unwrap().to_string(),
            v["entities_evaluated"].as_u64().unwrap(),
        )
    };
    // A PASS over zero evaluated tuples: the report says so.
    assert_eq!(
        status_of(&report, "arch.layer_isolation"),
        ("PASS".into(), 0)
    );
    assert_eq!(status_of(&report, "arch.layer_calls"), ("PASS".into(), 0));
    assert_eq!(
        status_of(&report, "arch.forbidden_external_imports"),
        ("PASS".into(), 0)
    );
    assert_eq!(report["no_evidence"], 0);
    let _ = fs::remove_dir_all(&tmp);
}

/// `(rule, tuple)` of every finding in `report["verdicts"][*]["findings"]`.
fn rule_tuples(report: &Value) -> BTreeSet<(String, Vec<String>)> {
    report["verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|v| v["findings"].as_array().into_iter().flatten())
        .map(|f| {
            (
                f["rule"].as_str().unwrap().to_string(),
                f["tuple"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t.as_str().unwrap().to_string())
                    .collect(),
            )
        })
        .collect()
}

fn entities_evaluated(report: &Value, rule: &str) -> u64 {
    report["verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["rule"] == rule)
        .unwrap_or_else(|| panic!("no verdict for {rule}: {report:#}"))["entities_evaluated"]
        .as_u64()
        .unwrap()
}

#[test]
fn forbidden_external_imports_partial_explicit_and_gapped_slots_on_orderdesk() {
    let (tmp, root) = example_project("slots_ext");
    let ruleset_path = root.join("siv/ruleset.siv");
    let expected_sqlalchemy = BTreeSet::from([(
        "arch.forbidden_external_imports".to_string(),
        vec![
            "python:orderdesk:orderdesk.adapters.sql_repo".to_string(),
            "external:python:SQLAlchemy:sqlalchemy".to_string(),
        ],
    )]);

    let run_case = |label: &str, use_line: &str| -> (Option<i32>, Value) {
        fs::write(
            &ruleset_path,
            format!("ruleset orderdesk {{\n  {use_line}\n}}\n"),
        )
        .unwrap();
        let (code, stdout, stderr) = siv(
            &root,
            &["--format", "json", "run", "--static", "--no-cache"],
        );
        let report = json(&stdout);
        assert_eq!(report["errors"], 0, "{label}: {report:#}\n{stderr}");
        assert_eq!(report["no_evidence"], 0, "{label}: {report:#}\n{stderr}");
        (code, report)
    };

    // Partial configuration (secondary slots omitted): SQLAlchemy is not implicitly forbidden.
    let (code, report) = run_case(
        "partial_only_forbidden_1",
        r#"use arch.forbidden_external_imports(layer: "orderdesk.adapters.sql_repo", forbidden_1: "requests")"#,
    );
    assert_eq!(code, Some(0), "{report:#}");
    assert_eq!(
        entities_evaluated(&report, "arch.forbidden_external_imports"),
        2
    );
    assert!(rule_tuples(&report).is_empty(), "{report:#}");

    // Explicit forbidden_1, explicit forbidden_2, gapped forbidden_3 (_2 omitted),
    // gapped forbidden_4 (_2 and _3 omitted), and explicit empty _2 with active _3 all produce
    // the exact same (rule, tuple) finding set.
    let active_cases = [
        (
            "explicit_slot_1",
            r#"use arch.forbidden_external_imports(layer: "orderdesk.adapters.sql_repo", forbidden_1: "SQLAlchemy")"#,
        ),
        (
            "explicit_slot_2",
            r#"use arch.forbidden_external_imports(layer: "orderdesk.adapters.sql_repo", forbidden_1: "requests", forbidden_2: "SQLAlchemy")"#,
        ),
        (
            "gapped_slot_3_with_2_omitted",
            r#"use arch.forbidden_external_imports(layer: "orderdesk.adapters.sql_repo", forbidden_1: "requests", forbidden_3: "SQLAlchemy")"#,
        ),
        (
            "gapped_slot_4_with_2_3_omitted",
            r#"use arch.forbidden_external_imports(layer: "orderdesk.adapters.sql_repo", forbidden_1: "requests", forbidden_4: "SQLAlchemy")"#,
        ),
        (
            "explicit_empty_slot_2_with_slot_3",
            r#"use arch.forbidden_external_imports(layer: "orderdesk.adapters.sql_repo", forbidden_1: "requests", forbidden_2: "", forbidden_3: "SQLAlchemy")"#,
        ),
    ];
    for (label, use_line) in active_cases {
        let (code, report) = run_case(label, use_line);
        assert_eq!(code, Some(1), "{label}: {report:#}");
        assert_eq!(
            entities_evaluated(&report, "arch.forbidden_external_imports"),
            2,
            "{label}"
        );
        assert_eq!(rule_tuples(&report), expected_sqlalchemy, "{label}");
    }

    // Explicit control on `orderdesk.domain` still reports the requests import.
    let (code, report) = run_case(
        "control_domain_requests",
        r#"use arch.forbidden_external_imports(layer: "orderdesk.domain", forbidden_1: "boto3", forbidden_3: "requests")"#,
    );
    assert_eq!(code, Some(1), "{report:#}");
    assert_eq!(
        rule_tuples(&report),
        BTreeSet::from([(
            "arch.forbidden_external_imports".to_string(),
            vec![
                "python:orderdesk:orderdesk.domain.services".to_string(),
                "external:python:requests:requests".to_string(),
            ],
        )])
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn layer_isolation_and_layer_calls_partial_explicit_and_gapped_slots_on_orderdesk() {
    let (tmp, root) = example_project("slots_layers");
    let ruleset_path = root.join("siv/ruleset.siv");
    let expected_layer_findings = BTreeSet::from([
        (
            "arch.layer_isolation".to_string(),
            vec![
                "python:orderdesk:orderdesk.domain.services".to_string(),
                "python:orderdesk:orderdesk.adapters.sql_repo".to_string(),
            ],
        ),
        (
            "arch.layer_calls".to_string(),
            vec![
                "python:orderdesk:`orderdesk.domain.services`/default_service().".to_string(),
                "python:orderdesk:`orderdesk.adapters.sql_repo`/make_repository().".to_string(),
            ],
        ),
    ]);

    let run_case = |label: &str, body: &str| -> (Option<i32>, Value) {
        fs::write(&ruleset_path, format!("ruleset orderdesk {{\n{body}\n}}\n")).unwrap();
        let (code, stdout, stderr) = siv(
            &root,
            &["--format", "json", "run", "--static", "--no-cache"],
        );
        let report = json(&stdout);
        assert_eq!(report["errors"], 0, "{label}: {report:#}\n{stderr}");
        assert_eq!(report["no_evidence"], 0, "{label}: {report:#}\n{stderr}");
        assert!(
            entities_evaluated(&report, "arch.layer_isolation") > 0,
            "{label}"
        );
        assert!(
            entities_evaluated(&report, "arch.layer_calls") > 0,
            "{label}"
        );
        (code, report)
    };

    // Partial configuration omitting forbidden_2..4 against non-imported `orderdesk.api`.
    let (code, report) = run_case(
        "partial_only_forbidden_1",
        r#"
  use arch.layer_isolation(layer: "orderdesk.domain", forbidden_1: "orderdesk.api")
  use arch.layer_calls(layer: "orderdesk.domain", forbidden_1: "orderdesk.api")
"#,
    );
    // Neither rule forbids adapters in this configuration, so both original
    // exceptions have become stale. No raw violation exists for either rule.
    assert_eq!(code, Some(1), "{report:#}");
    assert_eq!(report["stale_exceptions"].as_array().unwrap().len(), 2);
    assert!(rule_tuples(&report).is_empty(), "{report:#}");

    // Explicit _2, gapped _3 (_2 omitted), and gapped _4 (_2 and _3 omitted) must match.
    let cases = [
        (
            "explicit_slot_2",
            r#"
  use arch.layer_isolation(layer: "orderdesk.domain", forbidden_1: "orderdesk.api", forbidden_2: "orderdesk.adapters")
  use arch.layer_calls(layer: "orderdesk.domain", forbidden_1: "orderdesk.api", forbidden_2: "orderdesk.adapters")
"#,
        ),
        (
            "gapped_slot_3_with_2_omitted",
            r#"
  use arch.layer_isolation(layer: "orderdesk.domain", forbidden_1: "orderdesk.api", forbidden_3: "orderdesk.adapters")
  use arch.layer_calls(layer: "orderdesk.domain", forbidden_1: "orderdesk.api", forbidden_3: "orderdesk.adapters")
"#,
        ),
        (
            "gapped_slot_4_with_2_3_omitted",
            r#"
  use arch.layer_isolation(layer: "orderdesk.domain", forbidden_1: "orderdesk.api", forbidden_4: "orderdesk.adapters")
  use arch.layer_calls(layer: "orderdesk.domain", forbidden_1: "orderdesk.api", forbidden_4: "orderdesk.adapters")
"#,
        ),
    ];
    for (label, body) in cases {
        let (code, report) = run_case(label, body);
        assert_eq!(code, Some(1), "{label}: {report:#}");
        assert_eq!(rule_tuples(&report), expected_layer_findings, "{label}");
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn inactive_empty_slots_never_match_empty_package_or_empty_names() {
    let tmp = scratch("empty_slots");
    for dir in ["rulesets/code", "presets/code"] {
        copy_dir(&stdlib().join(dir), &tmp.join("stdlib").join(dir));
    }
    let root = tmp.join("stdlib/examples/synth_empty");
    fs::create_dir_all(root.join("siv")).unwrap();
    fs::write(
        root.join("siv/deps.toml"),
        r#"[rulesets]
siv-stdlib-code = { path = "../../../rulesets/code" }

[presets]
siv-stdlib-code-preset = { path = "../../../presets/code" }
"#,
    )
    .unwrap();
    fs::write(
        root.join("siv/runtime.toml"),
        "[solver]\nbinary = \"z3\"\ndefault_scope = 4\ntimeout_ms = 10000\n",
    )
    .unwrap();
    fs::write(
        root.join("siv/binder.siv"),
        "binder synth {\n  import preset \"siv-stdlib-code-preset\"\n}\n",
    )
    .unwrap();

    // Synthetic CodeGraph facts containing:
    // - ExternalModules with empty package, empty name, both empty, and a real package ("requests")
    // - A Namespace with empty name (`""`) containing a module imported/called by `app.domain`
    // - A normal forbidden layer (`app.adapters`) as positive control
    let facts_path = tmp.join("facts.jsonl");
    let facts = [
        r#"{"kind":"header","schema_version":1}"#,
        r#"{"kind":"entity","id":"ns:domain","type":"code.Namespace","attrs":{"language":"python","name":"app.domain","package":"app"},"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"entity","id":"ns:empty","type":"code.Namespace","attrs":{"language":"python","name":"","package":"app"},"source_file":"app/orphan.py","line":1}"#,
        r#"{"kind":"entity","id":"ns:adapters","type":"code.Namespace","attrs":{"language":"python","name":"app.adapters","package":"app"},"source_file":"app/adapters.py","line":1}"#,
        r#"{"kind":"entity","id":"mod:domain","type":"code.Module","attrs":{"language":"python","name":"app.domain.svc","package":"app"},"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"entity","id":"mod:empty_ns","type":"code.Module","attrs":{"language":"python","name":"orphan","package":"app"},"source_file":"app/orphan.py","line":1}"#,
        r#"{"kind":"entity","id":"mod:adapters","type":"code.Module","attrs":{"language":"python","name":"app.adapters.db","package":"app"},"source_file":"app/adapters.py","line":1}"#,
        r#"{"kind":"entity","id":"fn:domain","type":"code.Function","attrs":{"abstract":false,"extent":"","kind":"function","language":"python","name":"run","qualified_name":"app.domain.svc:run"},"source_file":"app/domain.py","line":5}"#,
        r#"{"kind":"entity","id":"fn:empty_ns","type":"code.Function","attrs":{"abstract":false,"extent":"","kind":"function","language":"python","name":"helper","qualified_name":"orphan:helper"},"source_file":"app/orphan.py","line":5}"#,
        r#"{"kind":"entity","id":"fn:adapters","type":"code.Function","attrs":{"abstract":false,"extent":"","kind":"function","language":"python","name":"query","qualified_name":"app.adapters.db:query"},"source_file":"app/adapters.py","line":5}"#,
        r#"{"kind":"entity","id":"ext:empty_pkg","type":"code.ExternalModule","attrs":{"language":"python","name":"local_c_ext","package":""},"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"entity","id":"ext:empty_name","type":"code.ExternalModule","attrs":{"language":"python","name":"","package":"some_pkg"},"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"entity","id":"ext:empty_both","type":"code.ExternalModule","attrs":{"language":"python","name":"","package":""},"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"entity","id":"ext:requests","type":"code.ExternalModule","attrs":{"language":"python","name":"requests","package":"requests"},"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"relation","name":"code.Namespace.contains","from":"ns:domain","to":["mod:domain"],"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"relation","name":"code.Namespace.contains","from":"ns:empty","to":["mod:empty_ns"],"source_file":"app/orphan.py","line":1}"#,
        r#"{"kind":"relation","name":"code.Namespace.contains","from":"ns:adapters","to":["mod:adapters"],"source_file":"app/adapters.py","line":1}"#,
        r#"{"kind":"relation","name":"code.Module.imports","from":"mod:domain","to":["mod:empty_ns"],"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"relation","name":"code.Module.imports","from":"mod:domain","to":["mod:adapters"],"source_file":"app/domain.py","line":2}"#,
        r#"{"kind":"relation","name":"code.Module.imports_external","from":"mod:domain","to":["ext:empty_pkg"],"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"relation","name":"code.Module.imports_external","from":"mod:domain","to":["ext:empty_name"],"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"relation","name":"code.Module.imports_external","from":"mod:domain","to":["ext:empty_both"],"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"relation","name":"code.Module.imports_external","from":"mod:domain","to":["ext:requests"],"source_file":"app/domain.py","line":1}"#,
        r#"{"kind":"relation","name":"code.Module.defines_function","from":"mod:domain","to":["fn:domain"],"source_file":"app/domain.py","line":5}"#,
        r#"{"kind":"relation","name":"code.Module.defines_function","from":"mod:empty_ns","to":["fn:empty_ns"],"source_file":"app/orphan.py","line":5}"#,
        r#"{"kind":"relation","name":"code.Module.defines_function","from":"mod:adapters","to":["fn:adapters"],"source_file":"app/adapters.py","line":5}"#,
        r#"{"kind":"relation","name":"code.Function.calls","from":"fn:domain","to":["fn:empty_ns"],"source_file":"app/domain.py","line":6}"#,
        r#"{"kind":"relation","name":"code.Function.calls","from":"fn:domain","to":["fn:adapters"],"source_file":"app/domain.py","line":7}"#,
    ]
    .join("\n");
    fs::write(&facts_path, format!("{facts}\n")).unwrap();

    std::fs::create_dir_all(root.join("siv/ingest")).unwrap();
    std::fs::write(
        root.join("siv/ingest/manual.siv"),
        include_str!("../../../stdlib/scip/schema.siv"),
    )
    .unwrap();
    // First write a valid ruleset so `siv ingest` can load the project cleanly.
    let ruleset_path = root.join("siv/ruleset.siv");
    fs::write(
        &ruleset_path,
        r#"ruleset synth {
  use arch.forbidden_external_imports(layer: "app.domain", forbidden_1: "boto3")
  use arch.layer_isolation(layer: "app.domain", forbidden_1: "app.api")
  use arch.layer_calls(layer: "app.domain", forbidden_1: "app.api")
}
"#,
    )
    .unwrap();
    let (code, stdout, stderr) = siv(&root, &["ingest", facts_path.to_str().unwrap()]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");

    // 1. Omitted/default "" secondary slots must NEVER match empty package, empty ext name,
    //    or empty Namespace.name, while still evaluating all real tuples.
    let (code, stdout, stderr) = siv(&root, &["--format", "json", "run", "--static"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    let report = json(&stdout);
    assert_eq!(report["errors"], 0, "{report:#}");
    assert_eq!(report["no_evidence"], 0, "{report:#}");
    assert_eq!(
        entities_evaluated(&report, "arch.forbidden_external_imports"),
        4
    );
    assert_eq!(entities_evaluated(&report, "arch.layer_isolation"), 2);
    assert_eq!(entities_evaluated(&report, "arch.layer_calls"), 2);
    assert!(
        rule_tuples(&report).is_empty(),
        "empty inactive slots must not match empty package/name/namespace: {report:#}"
    );

    // 2. Explicit "" in forbidden_1 or gapped secondary slots still only match the explicitly
    //    named non-empty prohibitions (`requests` and `app.adapters`).
    fs::write(
        &ruleset_path,
        r#"ruleset synth {
  use arch.forbidden_external_imports(layer: "app.domain", forbidden_1: "", forbidden_3: "requests")
  use arch.layer_isolation(layer: "app.domain", forbidden_1: "app.api", forbidden_3: "app.adapters")
  use arch.layer_calls(layer: "app.domain", forbidden_1: "app.api", forbidden_4: "app.adapters")
}
"#,
    )
    .unwrap();
    let (code, stdout, stderr) = siv(&root, &["--format", "json", "run", "--static"]);
    assert_eq!(code, Some(1), "{stdout}\n{stderr}");
    let report = json(&stdout);
    assert_eq!(report["errors"], 0, "{report:#}");
    assert_eq!(report["no_evidence"], 0, "{report:#}");
    assert_eq!(
        entities_evaluated(&report, "arch.forbidden_external_imports"),
        4
    );
    assert_eq!(entities_evaluated(&report, "arch.layer_isolation"), 2);
    assert_eq!(entities_evaluated(&report, "arch.layer_calls"), 2);
    assert_eq!(
        rule_tuples(&report),
        BTreeSet::from([
            (
                "arch.forbidden_external_imports".to_string(),
                vec!["mod:domain".to_string(), "ext:requests".to_string()],
            ),
            (
                "arch.layer_isolation".to_string(),
                vec!["mod:domain".to_string(), "mod:adapters".to_string()],
            ),
            (
                "arch.layer_calls".to_string(),
                vec!["fn:domain".to_string(), "fn:adapters".to_string()],
            ),
        ])
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn billing_and_shop_multi_target_scip_is_coherent_across_cold_incremental_inverted_forced_and_prune()
 {
    use siv_store::{CACHE_SCHEMA_VERSION, FactStore};

    let setup = |tag: &str, targets_toml: &str, include_ledger: bool| -> (PathBuf, PathBuf) {
        let tmp = scratch(tag);
        for dir in ["rulesets/code", "presets/code", "scip"] {
            copy_dir(&stdlib().join(dir), &tmp.join("stdlib").join(dir));
        }
        let root = tmp.join("stdlib/examples/multi_scip");
        fs::create_dir_all(root.join("siv")).unwrap();
        // Copy intact real SCIP indexes from L2 fixtures: Billing (`billing-py`) + Shop (`small`),
        // plus optional Ledger (`ledger-go`) control.
        let billing_src = stdlib().join("scip/l2/fixtures/large/input/billing-py/index.scip");
        let shop_src = stdlib().join("scip/l2/fixtures/small/input/index.scip");
        fs::create_dir_all(root.join("services/billing-py")).unwrap();
        fs::create_dir_all(root.join("services/shop")).unwrap();
        fs::copy(&billing_src, root.join("services/billing-py/index.scip")).unwrap();
        fs::copy(&shop_src, root.join("services/shop/index.scip")).unwrap();
        if include_ledger {
            let ledger_src = stdlib().join("scip/l2/fixtures/large/input/ledger-go/index.scip");
            fs::create_dir_all(root.join("services/ledger-go")).unwrap();
            fs::copy(&ledger_src, root.join("services/ledger-go/index.scip")).unwrap();
        }

        fs::write(
            root.join("siv/deps.toml"),
            r#"[rulesets]
siv-stdlib-code = { path = "../../../rulesets/code" }

[presets]
siv-stdlib-code-preset = { path = "../../../presets/code" }

[extractors]
siv-extract-scip = { path = "../../../scip" }
"#,
        )
        .unwrap();
        fs::write(
            root.join("siv/binder.siv"),
            "binder multi {\n  import preset \"siv-stdlib-code-preset\"\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("siv/ruleset.siv"),
            "ruleset multi {\n  use arch.no_import_cycles\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("siv/runtime.toml"),
            format!(
                "[solver]\nbinary = \"z3\"\ndefault_scope = 4\ntimeout_ms = 10000\n\n\
                 [extractors.siv-extract-scip]\ntargets = {targets_toml}\ntrusted = true\n"
            ),
        )
        .unwrap();
        (tmp, root)
    };

    let add_manual = |root: &Path| {
        std::fs::create_dir_all(root.join("siv/ingest")).unwrap();
        std::fs::write(
            root.join("siv/ingest/manual.siv"),
            "metamodel raw { entity Manual {} }",
        )
        .unwrap();
        let manual_path = root.parent().unwrap().join("manual.jsonl");
        fs::write(
            &manual_path,
            "{\"kind\":\"header\",\"schema_version\":1}\n\
             {\"kind\":\"entity\",\"id\":\"manual:sentinel\",\"type\":\"raw.Manual\",\"attrs\":{},\"source_file\":\"manual.py\",\"line\":1}\n",
        )
        .unwrap();
        let (code, stdout, stderr) = siv(root, &["ingest", manual_path.to_str().unwrap()]);
        assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    };

    let inspect_db = |root: &Path| -> (i64, usize, usize, Vec<(String, String)>, bool, i32) {
        let store = FactStore::open_project(root).unwrap();
        let schema_ver: i32 = store
            .connection()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        let scip_phys_rows: i64 = store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM raw_entities WHERE extractor_id = 'siv-extract-scip'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let st = store.stats().unwrap();
        let scip_distinct = st
            .entities_by_extractor
            .get("siv-extract-scip")
            .copied()
            .unwrap_or(0);
        let scip_rels: usize = store
            .load_all_relations()
            .unwrap()
            .into_iter()
            .filter(|r| r.extractor_id == "siv-extract-scip")
            .count();
        let mut typing_locs: Vec<(String, String)> = Vec::new();
        {
            let mut stmt = store
                .connection()
                .prepare(
                    "SELECT scope_key, source_file FROM raw_entities \
                     WHERE extractor_id = 'siv-extract-scip' AND id LIKE '%typing%' \
                     ORDER BY scope_key, source_file",
                )
                .unwrap();
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .unwrap();
            for row in rows {
                typing_locs.push(row.unwrap());
            }
        }
        let has_manual = store
            .load_all_entities()
            .unwrap()
            .iter()
            .any(|e| e.id == "manual:sentinel");
        (
            scip_phys_rows,
            scip_distinct,
            scip_rels,
            typing_locs,
            has_manual,
            schema_ver,
        )
    };

    let set_targets = |root: &Path, targets_toml: &str| {
        fs::write(
            root.join("siv/runtime.toml"),
            format!(
                "[solver]\nbinary = \"z3\"\ndefault_scope = 4\ntimeout_ms = 10000\n\n\
                 [extractors.siv-extract-scip]\ntargets = {targets_toml}\ntrusted = true\n"
            ),
        )
        .unwrap();
    };

    // A binary integration case must select both indexes even though
    // the live project has them as well. Only the fixture tree is visible.
    let (tmp, root) = setup(
        "scip_integration",
        r#"["services/billing-py", "services/shop"]"#,
        false,
    );
    let dir = root.join("siv/integration");
    fs::create_dir_all(&dir).unwrap();
    for (service, fixture) in [("billing-py", "billing.bin"), ("shop", "shop.bin")] {
        let bytes = fs::read(root.join(format!("services/{service}/index.scip"))).unwrap();
        assert!(std::str::from_utf8(&bytes).is_err());
        fs::write(dir.join(fixture), bytes).unwrap();
    }
    let case = dir.join("both.toml");
    let text = r#"[files]
"services/billing-py/index.scip" = { from = "billing.bin" }
"services/shop/index.scip" = { from = "shop.bin" }
[expect]
"arch.no_import_cycles" = "pass"
"#;
    let check = |text: &str, expected: i32| {
        fs::write(&case, text).unwrap();
        let (code, out, err) = siv(&root, &["--format", "json", "test", "--integration"]);
        assert_eq!(code, Some(expected), "{out} {err}");
        out
    };
    check(text, 0);
    let missing = text.replace("\"services/shop/index.scip\" = { from = \"shop.bin\" }", "");
    assert!(check(&missing, 3).contains("services/shop"));
    assert!(check(&text.replace("shop.bin", "../shop.bin"), 3).contains("sibling fixture"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("shop.bin"), dir.join("linked.bin")).unwrap();
        assert!(check(&text.replace("shop.bin", "linked.bin"), 3).contains("regular fixture"));
    }
    assert!(!root.join(".siv").exists());
    fs::remove_dir_all(tmp).unwrap();

    // 1. Grouped baseline (`["services"]`): 59 distinct IDs, 126 relations, PASS.
    let (tmp_grp, root_grp) = setup("scip_bs_grouped", "[\"services\"]", false);
    let (code, stdout, stderr) = siv(&root_grp, &["--format", "json", "run", "--static"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    let (grp_rows, grp_ids, grp_rels, grp_typing, _, ver) = inspect_db(&root_grp);
    assert_eq!(ver, CACHE_SCHEMA_VERSION);
    assert_eq!((grp_rows, grp_ids, grp_rels), (59, 59, 126));
    assert_eq!(grp_typing.len(), 1);
    let _ = fs::remove_dir_all(&tmp_grp);

    // 2. Cold separated (`["services/billing-py", "services/shop"]` on fresh DB + manual scope):
    //    MUST succeed (no ERROR 3), keeping both authentic `typing` provenances (60 physical rows,
    //    59 distinct IDs, 126 relations) and preserving manual facts.
    let (tmp_cold, root_cold) = setup(
        "scip_bs_cold",
        "[\"services/billing-py\", \"services/shop\"]",
        false,
    );
    add_manual(&root_cold);
    let (code, stdout, stderr) = siv(&root_cold, &["--format", "json", "run", "--static"]);
    assert_eq!(
        code,
        Some(0),
        "cold separated must PASS: {stdout}\n{stderr}"
    );
    let cold_state = inspect_db(&root_cold);
    assert_eq!(
        (
            cold_state.0,
            cold_state.1,
            cold_state.2,
            cold_state.4,
            cold_state.5
        ),
        (60, 59, 126, true, CACHE_SCHEMA_VERSION)
    );
    assert_eq!(
        cold_state.3.len(),
        2,
        "both scopes own authentic typing provenance: {:?}",
        cold_state.3
    );
    assert!(
        cold_state.3[0].0 == "services/billing-py"
            && cold_state.3[0].1.starts_with("services/billing-py/")
    );
    assert!(
        cold_state.3[1].0 == "services/shop" && cold_state.3[1].1.starts_with("services/shop/")
    );

    // 3. Forced `--no-cache` separated: exact same counts, provenances, PASS, and manual preserved.
    let (code, stdout, stderr) = siv(
        &root_cold,
        &["--format", "json", "run", "--static", "--no-cache"],
    );
    assert_eq!(
        code,
        Some(0),
        "--no-cache separated must PASS: {stdout}\n{stderr}"
    );
    assert_eq!(inspect_db(&root_cold), cold_state);

    // 3b. Both targets configured from the start, changing only ONE scope (`services/shop` dirty
    //     while `services/billing-py` hits cache): preserves exact `(60, 59, 126)` and manual facts.
    let (code, stdout, stderr) = siv(&root_cold, &["--format", "json", "run", "--static"]);
    assert_eq!(code, Some(0), "re-warm separated: {stdout}\n{stderr}");
    {
        let db = FactStore::default_db_path(&root_cold);
        let store = FactStore::open(&db).unwrap();
        store
            .connection()
            .execute(
                "DELETE FROM cache_entries WHERE extractor_id = 'siv-extract-scip' AND scope_key = 'services/shop'",
                [],
            )
            .unwrap();
    }
    let (code, stdout, stderr) = siv(&root_cold, &["--format", "json", "run", "--static"]);
    assert_eq!(
        code,
        Some(0),
        "single-scope dirty with both targets configured must PASS: {stdout}\n{stderr}"
    );
    assert_eq!(inspect_db(&root_cold), cold_state);

    // 4. Pruning one target (`services/billing-py`) leaves `services/shop`'s authentic `typing`
    //    row intact (no dangling endpoints) and preserves manual facts.
    set_targets(&root_cold, "[\"services/shop\"]");
    let (code, stdout, stderr) = siv(&root_cold, &["--format", "json", "run", "--static"]);
    assert_eq!(
        code,
        Some(0),
        "pruned to shop must PASS: {stdout}\n{stderr}"
    );
    let shop_only = inspect_db(&root_cold);
    assert!(shop_only.4, "manual scope must survive pruning");
    assert_eq!(
        shop_only.3.len(),
        1,
        "shop must retain its own typing provenance: {:?}",
        shop_only.3
    );
    assert_eq!(shop_only.3[0].0, "services/shop");
    assert!(shop_only.3[0].1.starts_with("services/shop/"));
    let _ = fs::remove_dir_all(&tmp_cold);

    // 5. Incremental Billing -> Billing+Shop AND Inverted Shop -> Shop+Billing:
    //    both converge to the exact same state as cold separated (60 rows, 59 IDs, 126 relations).
    for (tag, first, both) in [
        (
            "scip_bs_inc_ab",
            "[\"services/billing-py\"]",
            "[\"services/billing-py\", \"services/shop\"]",
        ),
        (
            "scip_bs_inc_ba",
            "[\"services/shop\"]",
            "[\"services/shop\", \"services/billing-py\"]",
        ),
    ] {
        let (tmp_inc, root_inc) = setup(tag, first, false);
        add_manual(&root_inc);
        let (code, stdout, stderr) = siv(&root_inc, &["--format", "json", "run", "--static"]);
        assert_eq!(code, Some(0), "{tag} step1: {stdout}\n{stderr}");

        set_targets(&root_inc, both);
        let (code, stdout, stderr) = siv(&root_inc, &["--format", "json", "run", "--static"]);
        assert_eq!(code, Some(0), "{tag} step2: {stdout}\n{stderr}");
        assert_eq!(
            inspect_db(&root_inc),
            cold_state,
            "{tag} incremental must match cold separated"
        );

        let (code, stdout, stderr) = siv(
            &root_inc,
            &["--format", "json", "run", "--static", "--no-cache"],
        );
        assert_eq!(code, Some(0), "{tag} --no-cache: {stdout}\n{stderr}");
        assert_eq!(
            inspect_db(&root_inc),
            cold_state,
            "{tag} --no-cache must match cold separated"
        );
        let _ = fs::remove_dir_all(&tmp_inc);
    }

    // 6. Control: Billing + Ledger (disjoint IDs) matches 57 IDs / 131 relations across cold,
    //    incremental, and `--no-cache`.
    let (tmp_bl, root_bl) = setup(
        "scip_bl_control",
        "[\"services/billing-py\", \"services/ledger-go\"]",
        true,
    );
    for args in [
        &["--format", "json", "run", "--static"][..],
        &["--format", "json", "run", "--static"][..],
        &["--format", "json", "run", "--static", "--no-cache"][..],
    ] {
        let (code, stdout, stderr) = siv(&root_bl, args);
        assert_eq!(code, Some(0), "billing+ledger {args:?}: {stdout}\n{stderr}");
        let st = inspect_db(&root_bl);
        assert_eq!((st.0, st.1, st.2), (57, 57, 131));
    }
    let _ = fs::remove_dir_all(&tmp_bl);
}
