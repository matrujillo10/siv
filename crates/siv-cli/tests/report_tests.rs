//! Guarantee Report surfaces of `siv run`: the human report (L1 status, coverage, real L2 tiers,
//! opaque rules, extractor blind spots) and `--format sarif` (SARIF 2.1.0, validated against the
//! official JSON schema, `tests/fixtures/sarif/`).

mod common;

use common::assert_valid_sarif;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn siv_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siv"))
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

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("siv_report_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_name() == ".siv" || e.file_name() == "__pycache__" {
            continue;
        }
        if src.is_dir() {
            copy_tree(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

fn repo_example(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(rel)
}

/// `siv --project <proj> [--format <format>] run <extra...>`.
fn run(proj: &Path, format: Option<&str>, extra: &[&str]) -> Output {
    let mut cmd = Command::new(siv_bin());
    cmd.arg("--project").arg(proj);
    if let Some(f) = format {
        cmd.args(["--format", f]);
    }
    cmd.arg("run").args(extra).output().unwrap()
}

fn stdout_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not a single JSON document ({e}): {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

// ---------------------------------------------------------------------------
// No-I/O-in-transaction example: a real extractor with declared blind spots.
// ---------------------------------------------------------------------------

fn quickstart_copy(tag: &str) -> (PathBuf, PathBuf) {
    let tmp = temp(tag);
    copy_tree(&repo_example("no-io-in-tx"), &tmp);
    let proj = tmp.join("quickstart");
    (tmp, proj)
}

#[test]
fn sarif_reports_finding_location_rule_metadata_and_extractor_blind_spots() {
    let (tmp, proj) = quickstart_copy("sarif_fail");
    let out = run(&proj, Some("sarif"), &[]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    // Nothing but the SARIF document on stdout.
    let doc = stdout_json(&out);
    assert_valid_sarif(&doc);
    assert_eq!(doc["version"], "2.1.0");

    let run0 = &doc["runs"][0];
    let driver = &run0["tool"]["driver"];
    assert_eq!(driver["name"], "siv");
    assert_eq!(driver["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        driver["informationUri"],
        "https://github.com/matrujillo10/siv"
    );
    let rules = driver["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0]["id"], "reliability.no_io_in_tx");
    assert!(
        rules[0]["shortDescription"]["text"]
            .as_str()
            .unwrap()
            .starts_with("Code running inside a database transaction"),
        "{}",
        rules[0]
    );
    assert_eq!(rules[0]["properties"]["docs"], "./docs/no_io_in_tx.md");
    assert_eq!(rules[0]["properties"]["l2Tier"], "declarative_exact");

    let results = run0["results"].as_array().unwrap();
    // One result per violating (transaction, external call) tuple (ADR-013).
    assert_eq!(results.len(), 2, "{results:?}");
    let r = &results[0];
    assert_eq!(r["ruleId"], "reliability.no_io_in_tx");
    assert_eq!(r["ruleIndex"], 0);
    assert_eq!(r["level"], "error");
    let loc = &r["locations"][0]["physicalLocation"];
    assert_eq!(loc["artifactLocation"]["uri"], "app/checkout.py");
    assert_eq!(loc["artifactLocation"]["uriBaseId"], "%SRCROOT%");
    assert_eq!(loc["region"]["startLine"], 6);
    assert_eq!(
        r["locations"][0]["logicalLocations"][0]["fullyQualifiedName"],
        "app.checkout.place#tx@6"
    );
    let fingerprints: Vec<&str> = results
        .iter()
        .map(|r| {
            r["partialFingerprints"]["sivViolation/v2"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert!(
        fingerprints
            .iter()
            .all(|f| f.starts_with("sha256:") && f.len() == 71),
        "{fingerprints:?}"
    );
    assert_ne!(fingerprints[0], fingerprints[1]);

    let base = run0["originalUriBaseIds"]["%SRCROOT%"]["uri"]
        .as_str()
        .unwrap();
    assert!(
        base.starts_with("file:///") && base.ends_with("/quickstart/"),
        "{base}"
    );

    let inv = &run0["invocations"][0];
    assert_eq!(inv["executionSuccessful"], true);
    assert_eq!(inv["exitCode"], 1);
    assert!(
        inv["toolExecutionNotifications"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // The extractor's declared blind spots travel with the log.
    let siv = &run0["properties"]["siv"];
    assert_eq!(siv["extractors"][0]["name"], "python-transactions");
    assert_eq!(
        siv["extractors"][0]["blindSpots"].as_array().unwrap().len(),
        8
    );
    assert_eq!(siv["l1"]["status"], "not_run");

    // Deterministic: a second run prints byte-identical SARIF.
    let again = run(&proj, Some("sarif"), &[]);
    assert_eq!(out.stdout, again.stdout);
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn human_report_has_header_l1_extractors_rule_and_blind_spot_sections() {
    let (tmp, proj) = quickstart_copy("human_fail");
    let out = run(&proj, None, &[]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("`{needle}` missing from:\n{text}"))
    };
    let header = pos("Guarantee Report (checkout) — total=1 pass=0 fail=1");
    let l1 = pos("L1 consistency: NOT RUN (");
    let ext = pos("python-transactions 0.3.0 — 5 entities, 4 relations, 8 declared blind spot(s)");
    let rule = pos("[FAIL] reliability.no_io_in_tx (L2: declarative_exact, 2 tuples)");
    let attributed = pos("extractors: python-transactions (8 declared blind spot(s)");
    let finding = pos("- app/checkout.py:6: ");
    let blind = pos("Blind spots (what a passing verdict does not cover):");
    let blind_ext = pos("extractor python-transactions (affects: reliability.no_io_in_tx)");
    assert!(header < l1 && l1 < ext && ext < rule, "{text}");
    assert!(
        rule < attributed && attributed < finding && finding < blind,
        "{text}"
    );
    assert!(blind < blind_ext, "{text}");
    assert!(text.contains("Module names come from file paths relative to the project root"));

    // JSON carries the same facts, attributed per rule.
    let json = stdout_json(&run(&proj, Some("json"), &[]));
    assert_eq!(json["l1"]["status"], "not_run");
    assert_eq!(json["extractors"][0]["name"], "python-transactions");
    assert_eq!(json["extractors"][0]["package"], "python-transactions");
    assert_eq!(
        json["extractors"][0]["blind_spots"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    assert_eq!(json["extractors"][0]["entities"], 5);
    assert_eq!(json["verdicts"][0]["extractors"][0], "python-transactions");
    assert_eq!(json["verdicts"][0]["opaque"], false);
    let backends = json["verdicts"][0]["backends"].as_array().unwrap();
    assert_eq!(backends.len(), 1);
    assert_eq!(backends[0]["l2_tier"], "declarative_exact");
    assert_eq!(backends[0]["entities_evaluated"], 2);
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn passing_project_is_a_valid_sarif_log_with_no_results_and_vacuous_pass_is_annotated() {
    let (tmp, proj) = quickstart_copy("pass");
    let file = proj.join("app/checkout.py");
    let fixed = std::fs::read_to_string(&file).unwrap().replace(
        r#"upload(f"audit/{order.id}", b"")"#,
        r#"transaction.on_commit(lambda: upload(f"audit/{order.id}", b""))"#,
    );
    std::fs::write(&file, &fixed).unwrap();

    let out = run(&proj, Some("sarif"), &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let doc = stdout_json(&out);
    assert_valid_sarif(&doc);
    let run0 = &doc["runs"][0];
    assert!(run0["results"].as_array().unwrap().is_empty());
    assert_eq!(run0["invocations"][0]["executionSuccessful"], true);
    assert_eq!(run0["invocations"][0]["exitCode"], 0);
    // The rule is still described (a clean run says which rules were checked).
    assert_eq!(
        run0["tool"]["driver"]["rules"][0]["id"],
        "reliability.no_io_in_tx"
    );

    let human = String::from_utf8(run(&proj, None, &[]).stdout).unwrap();
    assert!(
        human.contains("[PASS] reliability.no_io_in_tx (L2: declarative_exact, 2 tuples)"),
        "{human}"
    );

    // Dropping the transaction leaves nothing to evaluate: PASS, annotated; NO_EVIDENCE under
    // --strict-coverage, which SARIF reports as a notification (no finding to annotate).
    std::fs::write(&file, fixed.replace("@transaction.atomic\n", "")).unwrap();
    let human = String::from_utf8(run(&proj, None, &[]).stdout).unwrap();
    assert!(
        human.contains(
            "[PASS (0 tuples evaluated)] reliability.no_io_in_tx (L2: declarative_exact, 0 tuples)"
        ),
        "{human}"
    );
    let strict = run(&proj, Some("sarif"), &["--strict-coverage"]);
    assert_eq!(strict.status.code(), Some(2));
    let doc = stdout_json(&strict);
    assert_valid_sarif(&doc);
    let n = &doc["runs"][0]["invocations"][0]["toolExecutionNotifications"][0];
    assert_eq!(n["level"], "error");
    assert_eq!(n["associatedRule"]["id"], "reliability.no_io_in_tx");
    assert!(
        n["message"]["text"].as_str().unwrap().contains("0 tuples"),
        "{n}"
    );
    assert_eq!(
        doc["runs"][0]["invocations"][0]["executionSuccessful"],
        true
    );
    let _ = std::fs::remove_dir_all(tmp);
}

// ---------------------------------------------------------------------------
// A project mixing a FAIL (line 0), an ERROR, and an opaque rule without evidence.
// ---------------------------------------------------------------------------

const MIX_RULES: &str = r#"rule mix_pkg.positive on M {
  summary "v > 0"
  docs "https://example.com/docs/positive"
  invariant {
    for i: Item
    assert i.v > 0
  }
}
rule mix_pkg.next_positive on M {
  summary "v + 1 > 0"
  docs "d.md"
  invariant {
    for i: Item
    assert i.v + 1 > 0
  }
}
opaque rule mix_pkg.heuristic on M {
  summary "checked by an external program"
  reason "similarity heuristics"
  docs "d.md"
}
"#;

fn mix_project(tag: &str, facts: &[(&str, &str, i64, u64)], runtime: &str) -> (PathBuf, PathBuf) {
    let tmp = temp(tag);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"mix-pkg\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/r.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }\n",
    )
    .unwrap();
    std::fs::write(pkg.join("rules/r.siv"), MIX_RULES).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::write(
        proj.join("siv/deps.toml"),
        format!("[rulesets]\nmix-pkg = {{ path = \"{}\" }}\n", pkg.display()),
    )
    .unwrap();
    std::fs::write(proj.join("siv/runtime.toml"), runtime).unwrap();
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset consumer {\n  use mix_pkg.positive\n  use mix_pkg.next_positive\n  use mix_pkg.heuristic\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder consumer {\n  bind items: raw.Item as M.Item\n}\n",
    )
    .unwrap();
    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    std::fs::write(
        proj.join("siv/ingest/manual.siv"),
        "metamodel raw { entity Item { v: Int } }",
    )
    .unwrap();
    let lines: String = facts
        .iter()
        .map(|(id, file, v, line)| {
            format!(
                "{{\"kind\":\"entity\",\"id\":\"{id}\",\"type\":\"raw.Item\",\"attrs\":{{\"v\":{v}}},\"source_file\":\"{file}\",\"line\":{line}}}\n"
            )
        })
        .collect();
    let facts_path = tmp.join("facts.jsonl");
    std::fs::write(&facts_path, lines).unwrap();
    let st = Command::new(siv_bin())
        .arg("--project")
        .arg(&proj)
        .arg("ingest")
        .arg(&facts_path)
        .status()
        .unwrap();
    assert_eq!(st.code(), Some(0));
    (tmp, proj)
}

fn mixed(tag: &str) -> (PathBuf, PathBuf) {
    mix_project(
        tag,
        &[
            ("item:max", "src/ok.py", i64::MAX, 3),
            // Unknown line (0) and a path that needs percent-encoding.
            ("item:neg", "src dir/neg item.py", -5, 0),
        ],
        "",
    )
}

#[test]
fn sarif_covers_line_zero_error_rule_and_opaque_no_evidence() {
    let (tmp, proj) = mixed("mixed_sarif");
    let out = run(&proj, Some("sarif"), &[]);
    // ERROR (3) outranks FAIL (1) and blocking NO_EVIDENCE (2).
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let doc = stdout_json(&out);
    assert_valid_sarif(&doc);
    let run0 = &doc["runs"][0];

    // Rules sorted by id; ruleIndex points into them.
    let ids: Vec<&str> = run0["tool"]["driver"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "mix_pkg.heuristic",
            "mix_pkg.next_positive",
            "mix_pkg.positive"
        ]
    );
    let positive = &run0["tool"]["driver"]["rules"][2];
    assert_eq!(positive["helpUri"], "https://example.com/docs/positive");
    let heuristic = &run0["tool"]["driver"]["rules"][0];
    assert!(
        heuristic.get("helpUri").is_none(),
        "relative docs are not a URI: {heuristic}"
    );
    assert_eq!(heuristic["properties"]["opaque"], true);

    // The FAIL: one result, location without a region (line 0), path percent-encoded.
    let results = run0["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{results:?}");
    let r = &results[0];
    assert_eq!(r["ruleId"], "mix_pkg.positive");
    assert_eq!(r["ruleIndex"], 2);
    let phys = &r["locations"][0]["physicalLocation"];
    assert_eq!(phys["artifactLocation"]["uri"], "src%20dir/neg%20item.py");
    assert_eq!(phys["artifactLocation"]["uriBaseId"], "%SRCROOT%");
    assert!(
        phys.get("region").is_none(),
        "line 0 must not produce a region: {phys}"
    );

    // ERROR and NO_EVIDENCE rules are execution notifications, not results.
    let inv = &run0["invocations"][0];
    assert_eq!(inv["executionSuccessful"], false);
    assert_eq!(inv["exitCode"], 3);
    let notes = inv["toolExecutionNotifications"].as_array().unwrap();
    assert_eq!(notes.len(), 2, "{notes:?}");
    let error = notes
        .iter()
        .find(|n| n["associatedRule"]["id"] == "mix_pkg.next_positive")
        .unwrap();
    assert_eq!(error["level"], "error");
    assert!(
        error["message"]["text"]
            .as_str()
            .unwrap()
            .contains("integer overflow"),
        "{error}"
    );
    let opaque = notes
        .iter()
        .find(|n| n["associatedRule"]["id"] == "mix_pkg.heuristic")
        .unwrap();
    assert_eq!(opaque["level"], "error");
    assert_eq!(opaque["properties"]["blocking"], true);
    assert!(
        opaque["message"]["text"]
            .as_str()
            .unwrap()
            .contains("no configured Back-end"),
        "{opaque}"
    );
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn human_and_json_report_opaque_rule_evidence_state_and_real_tiers() {
    let (tmp, proj) = mixed("mixed_human_json");
    let human = String::from_utf8(run(&proj, None, &[]).stdout).unwrap();
    assert!(
        human.contains("[FAIL] mix_pkg.positive (L2: declarative_exact, 2 entities)"),
        "{human}"
    );
    // A line of 0 is "unknown", not `file:0`.
    assert!(human.contains("- src dir/neg item.py: "), "{human}");
    assert!(human.contains("[ERROR] mix_pkg.next_positive"), "{human}");
    assert!(
        human.contains("integer_overflow") || human.contains("IntegerOverflow"),
        "{human}"
    );
    assert!(
        human.contains("[NO_EVIDENCE] mix_pkg.heuristic (L2: none, coverage unknown) [opaque]"),
        "{human}"
    );
    assert!(
        human.contains(
            "opaque rule: excluded from L1, and no Back-end is configured, so nothing evaluates it"
        ),
        "{human}"
    );
    assert!(
        human.contains("Opaque rules (excluded from L1): mix_pkg.heuristic"),
        "{human}"
    );
    assert!(human.contains("Extractors: none ran"), "{human}");
    assert!(
        !human.contains("Blind spots"),
        "no blind spots were declared: {human}"
    );

    let json = stdout_json(&run(&proj, Some("json"), &[]));
    let heuristic = json["verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["rule"] == "mix_pkg.heuristic")
        .unwrap();
    assert_eq!(heuristic["opaque"], true);
    assert_eq!(heuristic["status"], "NO_EVIDENCE");
    assert!(heuristic["entities_evaluated"].is_null());
    assert_eq!(heuristic["coverage_kind"], "unknown");
    assert_eq!(heuristic["blocking_no_evidence"], true);
    assert!(
        heuristic.get("backends").is_none(),
        "no Back-end ran: {heuristic}"
    );
    assert_eq!(json["opaque_rules"][0], "mix_pkg.heuristic");
    assert_eq!(json["extractors"].as_array().unwrap().len(), 0);
    let _ = std::fs::remove_dir_all(tmp);
}

// ---------------------------------------------------------------------------
// L1 status: explicit `not_run`, or computed by `--l1`.
// ---------------------------------------------------------------------------

#[test]
fn l1_status_is_not_run_unless_requested_and_computed_with_l1_flag() {
    if !require_z3() {
        return;
    }
    // Consistent rules: L1 PASS, exit code unchanged.
    let (tmp, proj) = mix_project("l1_pass", &[("item:1", "x.py", 7, 1)], "");
    let json = stdout_json(&run(&proj, Some("json"), &[]));
    assert_eq!(json["l1"]["status"], "not_run");
    assert!(json["l1"]["reason"].as_str().unwrap().contains("--l1"));
    let with = run(&proj, Some("json"), &["--l1"]);
    let json = stdout_json(&with);
    assert_eq!(json["l1"]["status"], "pass", "{json}");
    assert_eq!(json["l1"]["scope"], 6);
    assert_eq!(json["l1"]["rules_checked"], 2);
    let human = String::from_utf8(run(&proj, None, &["--l1"]).stdout).unwrap();
    assert!(
        human.contains("L1 consistency: PASS, scope=6, rules=2"),
        "{human}"
    );
    let _ = std::fs::remove_dir_all(tmp);

    // Contradictory rules with no facts: every rule PASSes vacuously, only L1 can see it.
    let tmp = temp("l1_fail");
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"clash\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/r.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("rules/r.siv"),
        "rule clash.big on M {\n  summary \"v > 5\"\n  docs \"d.md\"\n  invariant {\n    for i: Item\n    assert i.v > 5\n  }\n}\nrule clash.small on M {\n  summary \"v < 3\"\n  docs \"d.md\"\n  invariant {\n    for i: Item\n    assert i.v < 3\n  }\n}\n",
    )
    .unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::write(
        proj.join("siv/deps.toml"),
        format!("[rulesets]\nclash = {{ path = \"{}\" }}\n", pkg.display()),
    )
    .unwrap();
    std::fs::write(proj.join("siv/runtime.toml"), "").unwrap();
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset c {\n  use clash.big\n  use clash.small\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder c {\n  bind items: raw.Item as M.Item\n}\n",
    )
    .unwrap();

    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    std::fs::write(
        proj.join("siv/ingest/manual.siv"),
        "metamodel raw { entity Item { v: Int } }",
    )
    .unwrap();

    let plain = run(&proj, Some("json"), &[]);
    assert_eq!(
        plain.status.code(),
        Some(0),
        "without --l1 the conflict is invisible: {plain:?}"
    );
    let with = run(&proj, Some("json"), &["--l1"]);
    assert_eq!(with.status.code(), Some(1), "{with:?}");
    let json = stdout_json(&with);
    assert_eq!(json["l1"]["status"], "fail");
    assert_eq!(json["exit_code"], 1);
    assert!(!json["l1"]["findings"].as_array().unwrap().is_empty());
    let human = String::from_utf8(run(&proj, None, &["--l1"]).stdout).unwrap();
    assert!(human.contains("L1 consistency: FAIL, scope=6"), "{human}");
    assert!(human.contains("conflicting core:"), "{human}");
    let sarif_out = run(&proj, Some("sarif"), &["--l1"]);
    assert_eq!(sarif_out.status.code(), Some(1), "{sarif_out:?}");
    let sarif = stdout_json(&sarif_out);
    assert_valid_sarif(&sarif);
    assert_eq!(
        sarif["runs"][0]["invocations"][0]["executionSuccessful"],
        true
    );
    let notes = sarif["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n["level"] == "error" && n["properties"]["kind"] == "l1"),
        "{notes:#?}"
    );
    assert_eq!(
        sarif["runs"][0]["properties"]["siv"]["l1"]["rulesChecked"],
        2
    );
    assert!(
        !sarif["runs"][0]["properties"]["siv"]["l1"]["findings"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        sarif["runs"][0]["properties"]["siv"]["summary"]["unclassified"],
        0
    );
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn l1_flag_with_unusable_solver_is_an_error_not_a_pass() {
    let (tmp, proj) = mix_project(
        "l1_nosolver",
        &[("item:1", "x.py", 7, 1)],
        "[solver]\nbinary = \"/nonexistent/z3\"\n",
    );
    let out = run(&proj, Some("json"), &["--l1"]);
    let json = stdout_json(&out);
    assert_eq!(json["l1"]["status"], "error", "{json}");
    assert!(
        json["l1"]["reason"]
            .as_str()
            .unwrap()
            .contains("/nonexistent/z3"),
        "{json}"
    );
    assert_eq!(out.status.code(), Some(3));
    let sarif = stdout_json(&run(&proj, Some("sarif"), &["--l1"]));
    assert_valid_sarif(&sarif);
    assert_eq!(
        sarif["runs"][0]["invocations"][0]["executionSuccessful"],
        false
    );
    let _ = std::fs::remove_dir_all(tmp);
}

// ---------------------------------------------------------------------------
// SARIF surface rules.
// ---------------------------------------------------------------------------

#[test]
fn sarif_run_that_cannot_load_the_project_is_still_one_valid_sarif_document() {
    let tmp = temp("sarif_err");
    let out = run(&tmp.join("missing"), Some("sarif"), &[]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let doc = stdout_json(&out);
    assert_valid_sarif(&doc);
    let inv = &doc["runs"][0]["invocations"][0];
    assert_eq!(inv["executionSuccessful"], false);
    assert_eq!(inv["exitCode"], 3);
    assert_eq!(inv["toolExecutionNotifications"][0]["level"], "error");
    assert!(doc["runs"][0]["results"].as_array().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn sarif_is_rejected_by_commands_other_than_run() {
    let tmp = temp("sarif_other");
    for cmd in [["verify"], ["doctor"], ["facts"]] {
        let out = Command::new(siv_bin())
            .arg("--project")
            .arg(&tmp)
            .args(["--format", "sarif"])
            .args(cmd)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{cmd:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{cmd:?}: nothing on stdout");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("only supported by `siv run`"),
            "{cmd:?}: {out:?}"
        );
    }
    let _ = std::fs::remove_dir_all(tmp);
}

// ---------------------------------------------------------------------------
// Golden set: extractor attribution follows the metamodels a rule ranges over.
// ---------------------------------------------------------------------------

#[test]
fn extractor_blind_spots_are_attributed_only_to_rules_their_facts_can_reach() {
    let tmp = temp("golden_attr");
    copy_tree(&repo_example("golden-set"), &tmp);
    let proj = tmp.join("project");
    let stdlib_sql = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../stdlib/sql")
        .canonicalize()
        .unwrap();
    let deps_path = proj.join("siv/deps.toml");
    let deps = std::fs::read_to_string(&deps_path)
        .unwrap()
        .replace("../../../../stdlib/sql", &stdlib_sql.display().to_string());
    std::fs::write(&deps_path, deps).unwrap();

    // Ensure `siv-extract-sql` is built next to `siv` and on PATH.
    let bin_dir = siv_bin().parent().unwrap().to_path_buf();
    if !bin_dir.join("siv-extract-sql").is_file() {
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(["build", "--locked", "-p", "siv-extract-sql"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("failed to build siv-extract-sql");
        assert!(status.success(), "cannot build siv-extract-sql");
    }
    let mut paths = vec![bin_dir];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path_env = std::env::join_paths(paths).unwrap();
    let out = Command::new(siv_bin())
        .env("PATH", &path_env)
        .arg("--project")
        .arg(&proj)
        .args(["--format", "json", "run", "--no-cache"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let json = stdout_json(&out);
    let names: Vec<&str> = json["extractors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["siv-extract-sql", "topology-json-extractor"]);
    let of = |rule: &str| -> Vec<String> {
        json["verdicts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["rule"] == rule)
            .unwrap_or_else(|| panic!("no verdict for {rule}: {json}"))
            .get("extractors")
            .map(|e| {
                e.as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(of("multi_tenant.require_column"), ["siv-extract-sql"]);
    assert_eq!(of("timeout_chain.ordered"), ["topology-json-extractor"]);
    // No extractor of this project emits anything the retention rule ranges over.
    assert!(of("retention.purge_expired").is_empty());
    // The optional checker affects the aggregate tier only when activated.
    let chain = json["verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["rule"] == "timeout_chain.ordered")
        .unwrap();
    let tiers: Vec<(&str, &str)> = chain["backends"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                b["backend_id"].as_str().unwrap(),
                b["l2_tier"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(
        tiers.contains(&("declarative:timeout_chain.ordered", "declarative_exact")),
        "{tiers:?}"
    );
    let active = tmp
        .join("packages/timeout-chain/backends/wasm-timeout-checker/backend.toml")
        .is_file();
    if active {
        assert!(tiers.contains(&("wasm-timeout-checker", "uncertified")));
        assert_eq!(tiers.len(), 2);
    } else {
        assert_eq!(tiers.len(), 1);
    }
    let tier = if active {
        "uncertified"
    } else {
        "declarative_exact"
    };
    assert_eq!(chain["l2_tier"], tier);
    let human_out = Command::new(siv_bin())
        .env("PATH", &path_env)
        .arg("--project")
        .arg(&proj)
        .arg("run")
        .output()
        .unwrap();
    let human = String::from_utf8(human_out.stdout).unwrap();
    assert!(
        human.contains(&format!("timeout_chain.ordered (L2: {tier},")),
        "{human}"
    );
    assert_eq!(human.contains("wasm-timeout-checker"), active, "{human}");
    if active {
        assert!(human.contains("L2=uncertified"), "{human}");
    }
    let _ = std::fs::remove_dir_all(tmp);
}

/// Control for the schema check: it is not vacuous, a wrong log is rejected.
#[test]
fn the_sarif_schema_check_rejects_invalid_logs() {
    let (tmp, proj) = quickstart_copy("sarif_control");
    let good = stdout_json(&run(&proj, Some("sarif"), &[]));
    let validator = common::sarif_validator();
    assert!(validator.is_valid(&good));
    let mut bad_level = good.clone();
    bad_level["runs"][0]["results"][0]["level"] = Value::from("fatal");
    assert!(!validator.is_valid(&bad_level));
    let mut no_version = good.clone();
    no_version.as_object_mut().unwrap().remove("version");
    assert!(!validator.is_valid(&no_version));
    let mut stray = good;
    stray["runs"][0]["tool"]["driver"]["bogus"] = Value::from(1);
    assert!(!validator.is_valid(&stray));
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn init_default_cwd_uses_canonical_dir_name_and_prefixes_digit_names() {
    let tmp = temp("init_digit");
    let proj = tmp.join("123-my-svc");
    std::fs::create_dir_all(&proj).unwrap();
    let out = Command::new(siv_bin())
        .current_dir(&proj)
        .arg("init")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let ruleset = std::fs::read_to_string(proj.join("siv/ruleset.siv")).unwrap();
    assert!(ruleset.contains("ruleset _123_my_svc"), "{ruleset}");
    let binder = Command::new(siv_bin())
        .current_dir(&proj)
        .args(["binder", "--resolved"])
        .output()
        .unwrap();
    assert_eq!(binder.status.code(), Some(0), "{binder:?}");
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn facts_stats_and_cache_clear_do_not_create_db_and_facts_requires_stats() {
    let tmp = temp("facts_nocreate");
    let db_path = tmp.join(".siv/cache/facts.db");

    let missing_flag = Command::new(siv_bin())
        .arg("--project")
        .arg(&tmp)
        .arg("facts")
        .output()
        .unwrap();
    assert_eq!(missing_flag.status.code(), Some(3), "{missing_flag:?}");
    assert!(
        String::from_utf8_lossy(&missing_flag.stderr).contains("siv facts --stats"),
        "{missing_flag:?}"
    );
    assert!(!db_path.exists());

    let stats_out = Command::new(siv_bin())
        .arg("--project")
        .arg(&tmp)
        .args(["--format", "json", "facts", "--stats"])
        .output()
        .unwrap();
    assert_eq!(stats_out.status.code(), Some(0), "{stats_out:?}");
    let stats = stdout_json(&stats_out);
    assert_eq!(stats["total_entities"], 0);
    assert_eq!(stats["total_relations"], 0);
    assert!(!db_path.exists(), "facts --stats must not create facts.db");

    let clear_out = Command::new(siv_bin())
        .arg("--project")
        .arg(&tmp)
        .args(["--format", "json", "cache", "clear"])
        .output()
        .unwrap();
    assert_eq!(clear_out.status.code(), Some(0), "{clear_out:?}");
    assert!(!db_path.exists(), "cache clear must not create facts.db");

    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn baseline_warnings_surface_in_json_human_and_sarif() {
    let (tmp, proj) = mix_project("baseline_warn", &[("item:1", "a.py", 7, 1)], "");
    let bdir = proj.join("siv/baselines");
    std::fs::create_dir_all(&bdir).unwrap();
    let empty_params = "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a";
    std::fs::write(
        bdir.join("orphan.rule.json"),
        format!(
            r#"{{"schema_version":2,"rule":"orphan.rule","params_hash":"{empty_params}","entries":[]}}"#
        ),
    )
    .unwrap();

    let json = stdout_json(&run(&proj, Some("json"), &[]));
    assert!(
        json["baseline_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("orphan.rule")),
        "{json}"
    );
    let human = String::from_utf8(run(&proj, None, &[]).stdout).unwrap();
    assert!(
        human.contains("[BASELINE WARNING]") && human.contains("orphan.rule"),
        "{human}"
    );
    let sarif = stdout_json(&run(&proj, Some("sarif"), &[]));
    assert_valid_sarif(&sarif);
    let notes = sarif["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .unwrap();
    assert!(
        notes.iter().any(|n| n["level"] == "warning"
            && n["properties"]["kind"] == "baseline_warning"
            && n["message"]["text"]
                .as_str()
                .unwrap()
                .contains("orphan.rule")),
        "{notes:#?}"
    );
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn baseline_check_ignores_git_dir_and_work_tree_env_vars() {
    let tmp = temp("git_hook_env");
    let target = tmp.join("target");
    let decoy = tmp.join("decoy");
    std::fs::create_dir_all(target.join("siv/baselines")).unwrap();
    std::fs::create_dir_all(&decoy).unwrap();

    let git = |dir: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&target, &["init", "-q", "-b", "main"]);
    git(&target, &["config", "user.email", "t@example.com"]);
    git(&target, &["config", "user.name", "t"]);
    std::fs::write(target.join("README.md"), "ok\n").unwrap();
    git(&target, &["add", "README.md"]);
    git(&target, &["commit", "-q", "-m", "init"]);

    git(&decoy, &["init", "-q", "-b", "other"]);

    // Point GIT_DIR / GIT_WORK_TREE at decoy (as a git hook in another repo would).
    let out = Command::new(siv_bin())
        .arg("--project")
        .arg(&target)
        .args(["baseline", "check", "--against", "main"])
        .env("GIT_DIR", decoy.join(".git"))
        .env("GIT_WORK_TREE", &decoy)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn sarif_omits_baselined_findings_by_default_and_emits_them_with_include_baselined() {
    let (tmp, proj) = quickstart_copy("sarif_baselined");
    let freeze = Command::new(siv_bin())
        .arg("--project")
        .arg(&proj)
        .args(["baseline", "freeze"])
        .output()
        .unwrap();
    assert_eq!(freeze.status.code(), Some(0), "{freeze:?}");

    let out = run(&proj, Some("sarif"), &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let doc = stdout_json(&out);
    assert_valid_sarif(&doc);
    let run0 = &doc["runs"][0];
    assert!(run0["results"].as_array().unwrap().is_empty(), "{doc:#}");
    assert_eq!(run0["properties"]["siv"]["summary"]["baselined"], 1);
    assert_eq!(run0["properties"]["siv"]["summary"]["baselinedFindings"], 2);
    let notes = run0["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .unwrap();
    let omitted = notes
        .iter()
        .find(|n| n["properties"]["kind"] == "baselined_omitted")
        .unwrap_or_else(|| panic!("no baselined_omitted note: {notes:#?}"));
    assert_eq!(omitted["level"], "note");
    assert_eq!(omitted["properties"]["count"], 2);
    assert!(
        omitted["message"]["text"]
            .as_str()
            .unwrap()
            .contains("2 baselined findings")
            && omitted["message"]["text"]
                .as_str()
                .unwrap()
                .contains("--include-baselined"),
        "{omitted:#}"
    );

    let included = run(&proj, Some("sarif"), &["--include-baselined"]);
    assert_eq!(included.status.code(), Some(0), "{included:?}");
    let doc_inc = stdout_json(&included);
    assert_valid_sarif(&doc_inc);
    let results = doc_inc["runs"][0]["results"].as_array().unwrap();
    assert_eq!(results.len(), 2, "{doc_inc:#}");
    for r in results {
        assert_eq!(r["baselineState"], "unchanged", "{r:#}");
        assert_eq!(r["suppressions"][0]["kind"], "external", "{r:#}");
        assert_eq!(r["suppressions"][0]["status"], "accepted", "{r:#}");
    }
    let notes_inc = doc_inc["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .unwrap();
    assert!(
        notes_inc
            .iter()
            .all(|n| n["properties"]["kind"] != "baselined_omitted"),
        "{notes_inc:#?}"
    );
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn strict_coverage_dangling_endpoints_are_coherent_across_human_json_sarif_and_exit_code() {
    let tmp = temp("strict_dangling");
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\n[ruleset]\nmetamodel = \"m.siv\"\nrules = [\"rules/r.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("m.siv"),
        "metamodel M {\n  entity A { n: Int }\n  entity B { n: Int }\n  relation A.links(B)\n}\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("rules/r.siv"),
        "rule p.ok on M {\n  summary \"n > 0\"\n  docs \"d.md\"\n  invariant { for a: A assert a.n > 0 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[rulesets]\np = { path = \"../../pkg\" }\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder b {\n  bind relation M.A.links as M.A.links\n}\n",
    )
    .unwrap();
    std::fs::write(proj.join("siv/ruleset.siv"), "ruleset app { use p.ok }\n").unwrap();

    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    std::fs::write(
        proj.join("siv/ingest/manual.siv"),
        "metamodel M { entity A { n?: Int } entity B { n: Int } relation A.links(B) }",
    )
    .unwrap();
    let facts = tmp.join("facts.jsonl");
    std::fs::write(
        &facts,
        concat!(
            "{\"kind\":\"entity\",\"id\":\"a1\",\"type\":\"M.A\",\"attrs\":{\"n\":1},\"source_file\":\"f.json\",\"line\":1}\n",
            "{\"kind\":\"relation\",\"name\":\"M.A.links\",\"from\":\"a1\",\"to\":\"ghost\",\"source_file\":\"f.json\",\"line\":2}\n",
        ),
    )
    .unwrap();
    let ing = Command::new(siv_bin())
        .arg("--project")
        .arg(&proj)
        .args(["ingest", facts.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(ing.status.success(), "{ing:?}");

    // Without --strict-coverage: exit 0, non-blocking warning in SARIF, blocking_dangling_endpoints omitted.
    let plain_json_out = run(&proj, Some("json"), &[]);
    assert_eq!(plain_json_out.status.code(), Some(0));
    let plain_json = stdout_json(&plain_json_out);
    assert_eq!(plain_json["exit_code"], 0);
    assert!(plain_json.get("blocking_dangling_endpoints").is_none());
    assert_eq!(
        plain_json["dangling_endpoints"].as_array().unwrap().len(),
        1
    );
    let plain_sarif = stdout_json(&run(&proj, Some("sarif"), &[]));
    assert_valid_sarif(&plain_sarif);
    let plain_notes = plain_sarif["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .unwrap();
    assert!(
        plain_notes.iter().any(|n| n["level"] == "warning"
            && n["properties"]["kind"] == "dangling_endpoint"
            && n["properties"]["blocking"] == false),
        "{plain_notes:#?}"
    );

    // With --strict-coverage: exit 2 across all formats, with explicit blocking explanation in
    // human, JSON, and SARIF (level = "error", blocking = true).
    let strict_human_out = run(&proj, None, &["--strict-coverage"]);
    assert_eq!(strict_human_out.status.code(), Some(2));
    let strict_human = String::from_utf8(strict_human_out.stdout).unwrap();
    assert!(
        strict_human.contains("DANGLING ENDPOINT — BLOCKING (--strict-coverage)")
            && strict_human.contains("NO_EVIDENCE (--strict-coverage): 1 dangling relation endpoint(s) block the run (exit 2)"),
        "{strict_human}"
    );

    let strict_json_out = run(&proj, Some("json"), &["--strict-coverage"]);
    assert_eq!(strict_json_out.status.code(), Some(2));
    let strict_json = stdout_json(&strict_json_out);
    assert_eq!(strict_json["exit_code"], 2);
    assert_eq!(strict_json["passed"], 1);
    assert_eq!(strict_json["blocking_dangling_endpoints"], true);
    assert_eq!(
        strict_json["dangling_endpoints"].as_array().unwrap().len(),
        1
    );

    let strict_sarif_out = run(&proj, Some("sarif"), &["--strict-coverage"]);
    assert_eq!(strict_sarif_out.status.code(), Some(2));
    let strict_sarif = stdout_json(&strict_sarif_out);
    assert_valid_sarif(&strict_sarif);
    let summary = &strict_sarif["runs"][0]["properties"]["siv"]["summary"];
    assert_eq!(summary["danglingEndpoints"], 1);
    assert_eq!(summary["blockingDanglingEndpoints"], true);
    let strict_notes = strict_sarif["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .unwrap();
    assert!(
        strict_notes.iter().any(|n| n["level"] == "error"
            && n["properties"]["kind"] == "dangling_endpoint"
            && n["properties"]["blocking"] == true
            && n["message"]["text"]
                .as_str()
                .unwrap()
                .contains("--strict-coverage")),
        "{strict_notes:#?}"
    );
    assert_eq!(
        strict_sarif["runs"][0]["invocations"][0]["executionSuccessful"],
        true
    );

    // Precedence FAIL (1) > NO_EVIDENCE (2): with a failing rule AND a dangling endpoint under
    // `--strict-coverage`, exit code is 1 across process, JSON, SARIF, and human never claims exit 2.
    std::fs::write(
        &facts,
        concat!(
            "{\"kind\":\"entity\",\"id\":\"a1\",\"type\":\"M.A\",\"attrs\":{\"n\":-5},\"source_file\":\"f.json\",\"line\":1}\n",
            "{\"kind\":\"relation\",\"name\":\"M.A.links\",\"from\":\"a1\",\"to\":\"ghost\",\"source_file\":\"f.json\",\"line\":2}\n",
        ),
    )
    .unwrap();
    let ing_fail = Command::new(siv_bin())
        .arg("--project")
        .arg(&proj)
        .args(["ingest", facts.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(ing_fail.status.success(), "{ing_fail:?}");

    let fail_human_out = run(&proj, None, &["--strict-coverage"]);
    assert_eq!(fail_human_out.status.code(), Some(1));
    let fail_human = String::from_utf8(fail_human_out.stdout).unwrap();
    assert!(
        fail_human.contains("DANGLING ENDPOINT — BLOCKING (--strict-coverage)")
            && fail_human.contains("effective exit 1")
            && !fail_human.contains("(exit 2)"),
        "{fail_human}"
    );
    let fail_json_out = run(&proj, Some("json"), &["--strict-coverage"]);
    assert_eq!(fail_json_out.status.code(), Some(1));
    let fail_json = stdout_json(&fail_json_out);
    assert_eq!(fail_json["exit_code"], 1);
    assert_eq!(fail_json["failed"], 1);
    assert_eq!(fail_json["blocking_dangling_endpoints"], true);
    let fail_sarif_out = run(&proj, Some("sarif"), &["--strict-coverage"]);
    assert_eq!(fail_sarif_out.status.code(), Some(1));
    let fail_sarif = stdout_json(&fail_sarif_out);
    assert_valid_sarif(&fail_sarif);
    assert_eq!(
        fail_sarif["runs"][0]["invocations"][0]["executionSuccessful"],
        true
    );
    assert_eq!(
        fail_sarif["runs"][0]["results"].as_array().unwrap().len(),
        1
    );
    assert!(
        fail_sarif["runs"][0]["invocations"][0]["toolExecutionNotifications"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["level"] == "error"
                && n["properties"]["kind"] == "dangling_endpoint"
                && n["properties"]["blocking"] == true),
        "{fail_sarif:#}"
    );

    // Precedence ERROR (3) > NO_EVIDENCE (2): with a data-quality ERROR AND a dangling endpoint
    // under `--strict-coverage`, exit code is 3 across process, JSON, SARIF (`executionSuccessful = false`),
    // and human reports effective exit 3 rather than `(exit 2)`.
    std::fs::write(
        &facts,
        concat!(
            "{\"kind\":\"entity\",\"id\":\"a1\",\"type\":\"M.A\",\"attrs\":{},\"source_file\":\"f.json\",\"line\":1}\n",
            "{\"kind\":\"relation\",\"name\":\"M.A.links\",\"from\":\"a1\",\"to\":\"ghost\",\"source_file\":\"f.json\",\"line\":2}\n",
        ),
    )
    .unwrap();
    let ing_err = Command::new(siv_bin())
        .arg("--project")
        .arg(&proj)
        .args(["ingest", facts.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(ing_err.status.success(), "{ing_err:?}");

    let err_human_out = run(&proj, None, &["--strict-coverage"]);
    assert_eq!(err_human_out.status.code(), Some(3));
    let err_human = String::from_utf8(err_human_out.stdout).unwrap();
    assert!(
        err_human.contains("DANGLING ENDPOINT — BLOCKING (--strict-coverage)")
            && err_human.contains("effective exit 3")
            && !err_human.contains("(exit 2)"),
        "{err_human}"
    );
    let err_json_out = run(&proj, Some("json"), &["--strict-coverage"]);
    assert_eq!(err_json_out.status.code(), Some(3));
    let err_json = stdout_json(&err_json_out);
    assert_eq!(err_json["exit_code"], 3);
    assert_eq!(err_json["errors"], 1);
    assert_eq!(err_json["blocking_dangling_endpoints"], true);
    let err_sarif_out = run(&proj, Some("sarif"), &["--strict-coverage"]);
    assert_eq!(err_sarif_out.status.code(), Some(3));
    let err_sarif = stdout_json(&err_sarif_out);
    assert_valid_sarif(&err_sarif);
    assert_eq!(
        err_sarif["runs"][0]["invocations"][0]["executionSuccessful"],
        false
    );
    assert!(
        err_sarif["runs"][0]["invocations"][0]["toolExecutionNotifications"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["level"] == "error"
                && n["properties"]["kind"] == "dangling_endpoint"
                && n["properties"]["blocking"] == true),
        "{err_sarif:#}"
    );

    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn profile_is_opt_in_and_preserves_the_failing_report() {
    let (tmp, proj) = quickstart_copy("profile");
    let cold = run(&proj, Some("json"), &["--profile"]);
    assert_eq!(cold.status.code(), Some(1), "{cold:?}");
    let mut actual = stdout_json(&cold);
    let profile = actual.as_object_mut().unwrap().remove("profile").unwrap();
    let ordinary = stdout_json(&run(&proj, Some("json"), &[]));
    assert_eq!(actual, ordinary);
    assert!(ordinary.get("profile").is_none());
    assert_eq!(profile["extractors"][0]["scopes_extracted"], 1);
    assert_eq!(profile["extractors"][0]["cache_hits"], 0);
    assert!(profile["extractors"][0]["files"].as_u64().unwrap() > 1);
    assert_eq!(profile["rules"][0]["rule"], actual["verdicts"][0]["rule"]);
    assert_eq!(
        profile["rules"][0]["subjects"],
        actual["verdicts"][0]["entities_evaluated"]
    );
    assert_eq!(
        profile["rules"][0]["findings"],
        actual["verdicts"][0]["findings"].as_array().unwrap().len()
    );
    assert!(profile["rules"][0]["backends"][0]["elapsed_ms"].is_number());
    assert!(profile.get("solver_queries").is_none());
    let binding = &profile["binding_ms"];
    for phase in [
        "read_entities",
        "read_relations",
        "schema_and_indexes",
        "entities",
        "resolve_relations",
        "write_relations",
        "attributes_and_validation",
        "commit",
    ] {
        assert!(binding[phase].is_number(), "{phase}: {binding}");
    }
    assert_within(binding, &profile["stages"]["binding"]);
    let sql = &profile["rules"][0]["sql_ms"];
    for phase in ["lower", "prepare_graph", "violations", "coverage"] {
        assert!(sql[phase].is_number(), "{phase}: {sql}");
    }
    assert_within(sql, &profile["rules"][0]["backends"][0]["elapsed_ms"]);
    let sum: f64 = profile["stages"]
        .as_object()
        .unwrap()
        .values()
        .map(|d| d.as_f64().unwrap())
        .sum();
    assert!(profile["total_ms"].as_f64().unwrap() + 0.000001 >= sum);
    let warm = stdout_json(&run(&proj, Some("json"), &["--profile"]));
    let e = &warm["profile"]["extractors"][0];
    assert_eq!(e["hit_rate"], 1.0);
    assert_eq!(e["entities_written"], 0);
    assert_eq!(e["entities"], actual["extractors"][0]["entities"]);
    let forced = stdout_json(&run(&proj, Some("json"), &["--profile", "--no-cache"]));
    assert_eq!(forced["profile"]["extractors"][0]["hit_rate"], 0.0);
    let human = run(&proj, None, &["--profile"]);
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(text.contains("Execution profile"));
    let (_, profile) = text.split_once("Execution profile").unwrap();
    let (binding, sql) = profile.split_once("Declarative SQL breakdown").unwrap();
    assert!(binding.find("read_entities").unwrap() < binding.find("schema_and_indexes").unwrap());
    assert!(binding.find("attributes_and_validation").unwrap() < binding.find("commit").unwrap());
    assert!(sql.find("lower").unwrap() < sql.find("prepare_graph").unwrap());
    assert!(sql.find("violations").unwrap() < sql.find("coverage").unwrap());
    assert!(!text.contains("Slowest solver queries"));
    assert_eq!(
        run(&proj, Some("sarif"), &["--profile"]).status.code(),
        Some(2)
    );
    assert_eq!(
        run(&proj, None, &["--profile", "--govern"]).status.code(),
        Some(2)
    );
    std::fs::remove_dir_all(tmp).unwrap();
}

fn assert_within(parts: &Value, total: &Value) {
    let sum: f64 = parts
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_f64().unwrap())
        .sum();
    assert!(
        sum <= total.as_f64().unwrap() + 0.000001,
        "{parts} exceed {total}"
    );
}

#[test]
fn profile_attributes_queries_to_their_rules_and_solver_probes() {
    if !require_z3() {
        return;
    }
    let (tmp, proj) = mix_project("profile_l1", &[("item:1", "x.py", 7, 1)], "");
    let ordinary = run(&proj, Some("json"), &["--l1"]);
    let detailed = run(&proj, Some("json"), &["--l1", "--profile"]);
    assert_eq!(ordinary.status.code(), detailed.status.code());
    let mut actual = stdout_json(&detailed);
    let profile = actual.as_object_mut().unwrap().remove("profile").unwrap();
    assert_eq!(actual, stdout_json(&ordinary));
    let rules = profile["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 3);
    for (r, v) in rules.iter().zip(actual["verdicts"].as_array().unwrap()) {
        assert_eq!(r["rule"], v["rule"]);
        if r["rule"] == "mix_pkg.heuristic" {
            assert!(r.get("sql_ms").is_none());
        } else {
            assert!(r["sql_ms"]["violations"].is_number());
            assert_within(&r["sql_ms"], &r["backends"][0]["elapsed_ms"]);
        }
    }
    let probes = profile["solver_queries"].as_array().unwrap();
    assert_eq!(probes[0]["kind"], "global");
    assert_eq!(probes[0]["result"], "sat");
    let subjects: Vec<_> = probes
        .iter()
        .filter(|p| p["kind"] == "redundancy")
        .map(|p| p["subject"].as_str().unwrap())
        .collect();
    assert_eq!(subjects, ["mix_pkg.positive", "mix_pkg.next_positive"]);
    let probe_ms: f64 = probes
        .iter()
        .map(|p| p["elapsed_ms"].as_f64().unwrap())
        .sum();
    assert!(probe_ms <= profile["stages"]["l1"].as_f64().unwrap() + 0.000001);
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn a_missing_selection_aborts_before_opening_the_cache_even_with_other_targets() {
    let (tmp, proj) = quickstart_copy("empty_target");
    let runtime = proj.join("siv/runtime.toml");
    std::fs::create_dir(proj.join("more")).unwrap();
    std::fs::write(proj.join("more/notes.txt"), "unselected").unwrap();
    let configure = |target: &str| {
        std::fs::write(
            &runtime,
            format!("[extractors.python-transactions]\ntrusted=true\ntargets=['app', {target}]\n"),
        )
        .unwrap();
    };
    configure("'more'");
    for args in [&[][..], &["--no-cache"], &["--strict-coverage"]] {
        let out = run(&proj, Some("json"), args);
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        let doc = stdout_json(&out);
        assert_eq!(doc["status"], "aborted");
        assert_eq!(doc["phase"], "preflight");
        assert_eq!(doc["diagnostics"][0]["extractor"], "python-transactions");
        assert!(
            doc["message"]
                .as_str()
                .unwrap()
                .contains("'more' matched 0 files")
        );
        assert!(doc.get("verdicts").is_none());
        assert!(!proj.join(".siv/cache/facts.db").exists());
    }
    configure("{path='more', optional=true}");
    let doc = stdout_json(&run(&proj, Some("json"), &[]));
    assert_eq!(doc["status"], "completed", "{doc}");
    let targets = &doc["extractors"][0]["targets"];
    assert_eq!(targets[0]["path"], "app");
    assert_eq!(targets[0]["optional"], false);
    assert!(targets[0]["matched_files"].as_u64().unwrap() > 0);
    assert_eq!(
        targets[1],
        serde_json::json!({"path":"more", "optional":true, "matched_files":0})
    );
    assert_eq!(doc["verdicts"][0]["coverage_kind"], "tuples");
    let hot = stdout_json(&run(&proj, Some("json"), &["--profile"]));
    assert_eq!(hot["extractors"][0]["targets"], *targets);
    assert_eq!(hot["profile"]["extractors"][0]["scopes_extracted"], 0);
    let human = String::from_utf8(run(&proj, None, &[]).stdout).unwrap();
    assert!(
        human.contains("target more (optional): 0 matched files"),
        "{human}"
    );

    // A cache hit cannot bypass a changed target policy.
    configure("'more'");
    assert_eq!(run(&proj, None, &[]).status.code(), Some(3));
    configure("{path='more', optional=true, typo=true}");
    assert_eq!(run(&proj, None, &[]).status.code(), Some(3));
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn rule_counts_describe_the_domain_independently_of_file_selection() {
    let (tmp, proj) = quickstart_copy("coverage_unit");
    for (invariant, kind, count, label) in [
        (
            "for n: CallNode when n.kind == \"missing\" forbid true",
            "entities",
            Some(0),
            "0 entities",
        ),
        (
            "assert count(n: CallNode) > 0",
            "global",
            None,
            "subject count not applicable",
        ),
        (
            "assert exists n: CallNode where n.kind == \"tx_scope\"",
            "witnesses",
            Some(1),
            "1 witness",
        ),
        (
            r#"assert exists n: CallNode where exists m: CallNode where n.kind == "tx_scope" and m.kind == "external_io""#,
            "witness_tuples",
            Some(2),
            "2 witness tuples",
        ),
    ] {
        let rule = format!(
            "rule reliability.no_io_in_tx on Execution {{\n summary \"Count\"\n docs \"./docs/no_io_in_tx.md\"\n invariant {{ {invariant} }}\n}}\n"
        );
        std::fs::write(tmp.join("rules/no_io_in_tx.siv"), rule).unwrap();
        let result = run(&proj, Some("json"), &["--profile"]);
        let doc = stdout_json(&result);
        assert_eq!(result.status.code(), Some(0), "{doc}");
        assert!(
            doc["extractors"][0]["targets"][0]["matched_files"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(doc["profile"]["rules"][0]["coverage_kind"], kind);
        assert_eq!(doc["verdicts"][0]["coverage_kind"], kind);
        assert_eq!(doc["verdicts"][0]["backends"][0]["coverage_kind"], kind);
        assert_eq!(
            doc["verdicts"][0]["entities_evaluated"],
            serde_json::json!(count)
        );
        let text = String::from_utf8(run(&proj, None, &[]).stdout).unwrap();
        assert!(text.contains(label), "{text}");
        let strict = run(&proj, Some("json"), &["--strict-coverage"]);
        assert_eq!(
            strict.status.code(),
            Some(if count.unwrap_or(0) == 0 { 2 } else { 0 })
        );
    }
    std::fs::remove_dir_all(tmp).unwrap();
}
