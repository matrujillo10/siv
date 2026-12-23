//! The starter Data ruleset over `siv-extract-sql` (`stdlib/rulesets/data`, `stdlib/presets/data`)
//! through the real host: L2 certification of the ruleset, and `siv run` on a copy of the example
//! consumer project `stdlib/examples/data` (exact findings, parameters, monotonic baseline, SARIF).
//! The extractor binary is resolved on `PATH` exactly as a user's `siv.extractor.toml` is.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;
use common::assert_valid_sarif;

fn siv_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siv"))
}

fn stdlib(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../stdlib")
        .join(rel)
        .canonicalize()
        .unwrap()
}

/// Directory holding `siv-extract-sql`: next to `siv` in the target directory. `cargo test
/// --workspace` builds it; running only `-p siv-cli` does not, so build it then.
fn extractor_dir() -> PathBuf {
    let dir = siv_bin().parent().unwrap().to_path_buf();
    if !dir.join("siv-extract-sql").is_file() {
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(["build", "--locked", "-p", "siv-extract-sql"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("failed to run cargo build -p siv-extract-sql");
        assert!(status.success(), "cannot build siv-extract-sql");
    }
    assert!(
        dir.join("siv-extract-sql").is_file(),
        "siv-extract-sql not found in {}",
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

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            fs::copy(e.path(), target).unwrap();
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("siv_stdlib_data_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn stdlib_data_ruleset_is_l2_certified() {
    // Certification writes scratch data: run it on a copy, never inside the repository.
    let tmp = scratch("l2");
    let pkg = tmp.join("data");
    copy_dir(&stdlib("rulesets/data"), &pkg);
    let out = Command::new(siv_bin())
        .args(["test-l2", pkg.to_str().unwrap()])
        .env("PATH", path_with(&extractor_dir()))
        .output()
        .expect("failed to execute siv test-l2");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("L2 CERTIFIED"), "{stdout}");
    for rule in [
        "data.tenant_column",
        "data.rls_enabled",
        "data.rls_has_policy",
        "data.primary_key",
        "data.foreign_key_indexed",
    ] {
        assert!(
            stdout.contains(&format!("[backend PASS] declarative:{rule} ")),
            "{rule} is not certified:\n{stdout}"
        );
    }
    let _ = fs::remove_dir_all(&tmp);
}

/// A scratch copy of `stdlib/examples/data` whose path dependencies are made absolute (the
/// example refers to its siblings by relative path).
struct Project {
    root: PathBuf,
}

impl Project {
    fn new(name: &str) -> Project {
        let root = scratch(name);
        copy_dir(&stdlib("examples/data"), &root);
        let deps = fs::read_to_string(root.join("siv/deps.toml")).unwrap();
        let base = stdlib("examples/data/siv");
        let abs = |rel: &str| base.join(rel).canonicalize().unwrap();
        let deps = deps
            .replace(
                "../../../rulesets/data",
                abs("../../../rulesets/data").to_str().unwrap(),
            )
            .replace(
                "../../../presets/data",
                abs("../../../presets/data").to_str().unwrap(),
            )
            .replace("../../../sql", abs("../../../sql").to_str().unwrap());
        assert!(!deps.contains("../"), "unrewritten dependency in {deps}");
        fs::write(root.join("siv/deps.toml"), deps).unwrap();
        Project { root }
    }

    fn siv(&self, args: &[&str]) -> Output {
        Command::new(siv_bin())
            .args(["--project", self.root.to_str().unwrap()])
            .args(args)
            .env("PATH", path_with(&extractor_dir()))
            .output()
            .expect("failed to execute siv")
    }

    fn run_json(&self, extra: &[&str]) -> (Option<i32>, Value) {
        let out = self.siv(&[&["--format", "json", "run", "--static"], extra].concat());
        let doc = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout is not JSON ({e}): {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.code(), doc)
    }

    fn write(&self, rel: &str, content: &str) {
        fs::write(self.root.join(rel), content).unwrap();
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// `(rule, violating entity ids sorted)` for every rule that has findings, plus each finding's
/// `source_file:line`.
fn findings(report: &Value) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    for v in report["verdicts"].as_array().unwrap() {
        let mut ids: Vec<String> = v["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                let tuple = f["tuple"].as_array().unwrap();
                assert_eq!(
                    tuple.len(),
                    1,
                    "every Data rule quantifies one variable: {f}"
                );
                format!(
                    "{} @ {}:{}",
                    tuple[0].as_str().unwrap(),
                    f["source_file"].as_str().unwrap(),
                    f["line"]
                )
            })
            .collect();
        ids.sort();
        if !ids.is_empty() {
            out.push((v["rule"].as_str().unwrap().to_string(), ids));
        }
    }
    out.sort();
    out
}

fn expected(rows: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    let mut v: Vec<_> = rows
        .iter()
        .map(|(r, ids)| (r.to_string(), ids.iter().map(|s| s.to_string()).collect()))
        .collect();
    v.sort();
    v
}

const M002: &str = "db/migrations/002_billing_and_audit.sql";
const M003: &str = "db/migrations/003_indexes_and_rls.sql";

#[test]
fn example_project_reports_exactly_the_intended_violations() {
    let proj = Project::new("findings");
    let (code, report) = proj.run_json(&["--no-cache"]);
    assert_eq!(code, Some(1), "{report:#}");
    assert_eq!(report["exit_code"], 1);
    assert_eq!(report["total_invariants"], 5);
    assert_eq!(report["failed"], 5);
    assert_eq!(report["errors"], 0);
    assert_eq!(report["unclassified"].as_array().unwrap().len(), 0);

    assert_eq!(
        findings(&report),
        expected(&[
            (
                "data.tenant_column",
                &[
                    &format!("sql:public.projects @ {M003}:14"),
                    &format!("sql:public.tasks @ {M003}:19"),
                ],
            ),
            // `require_force: true` in the example's ruleset: invoices never enabled it,
            // api_keys enabled it without FORCE.
            (
                "data.rls_enabled",
                &[
                    &format!("sql:public.api_keys @ {M003}:27"),
                    &format!("sql:public.invoices @ {M002}:1"),
                ],
            ),
            (
                "data.rls_has_policy",
                &[&format!("sql:public.audit_log @ {M003}:33")],
            ),
            // legacy_import has no key either: the documented exception waives it, the
            // finding for audit_log stays.
            (
                "data.primary_key",
                &[&format!("sql:public.audit_log @ {M003}:33")],
            ),
            (
                "data.foreign_key_indexed",
                &["sql:public.tasks#fk:tasks_project_id_fkey @ db/migrations/001_core.sql:31"],
            ),
        ])
    );

    // Entities evaluated per rule: tenant-scoped tables (6: organizations, countries and
    // legacy_import are excluded), all tables (8), foreign keys (6).
    let evaluated = |rule: &str| {
        report["verdicts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["rule"] == rule)
            .unwrap()["entities_evaluated"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(evaluated("data.tenant_column"), 6);
    assert_eq!(evaluated("data.rls_enabled"), 6);
    assert_eq!(evaluated("data.rls_has_policy"), 6);
    assert_eq!(evaluated("data.primary_key"), 8);
    assert_eq!(evaluated("data.foreign_key_indexed"), 6);

    // The extractor's declared blind spots reach the rules that read its facts.
    let ext = report["extractors"].as_array().unwrap();
    assert_eq!(ext.len(), 1);
    assert_eq!(ext[0]["name"], "sql");
}

#[test]
fn rule_parameters_change_the_verdict() {
    let proj = Project::new("params");
    // Default `require_force: false`: api_keys is enabled, so only invoices fails.
    proj.write(
        "siv/ruleset.siv",
        "ruleset taskboard {\n  use data.rls_enabled\n  use data.tenant_column(column_name: \"org_id\")\n}\n",
    );
    let (code, report) = proj.run_json(&["--no-cache"]);
    assert_eq!(code, Some(1));
    let got = findings(&report);
    let by_rule = |rule: &str| got.iter().find(|(r, _)| r == rule).map(|(_, v)| v.clone());
    assert_eq!(
        by_rule("data.rls_enabled").unwrap(),
        [format!("sql:public.invoices @ {M002}:1")]
    );
    // Nothing has an `org_id` column: all six tenant tables fail.
    assert_eq!(by_rule("data.tenant_column").unwrap().len(), 6);
}

#[test]
fn baseline_freeze_makes_the_run_green_and_a_new_violation_still_fails() {
    let proj = Project::new("baseline");
    let freeze = proj.siv(&["baseline", "freeze"]);
    assert_eq!(freeze.status.code(), Some(0), "{freeze:?}");

    let (code, report) = proj.run_json(&["--no-cache"]);
    assert_eq!(code, Some(0), "{report:#}");
    assert_eq!(report["failed"], 0);
    assert_eq!(report["baselined"], 5);
    assert_eq!(report["baselined_findings"], 7);
    assert!(
        report["verdicts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["status"] == "BASELINED"),
        "{report:#}"
    );
    let human = proj.siv(&["run", "--static", "--no-cache"]);
    assert_eq!(human.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&human.stdout).contains("[BASELINED] data.primary_key"),
        "{}",
        String::from_utf8_lossy(&human.stdout)
    );

    // A new table without a primary key is a new violation: the baseline does not hide it.
    proj.write(
        "db/migrations/004_notes.sql",
        "CREATE TABLE notes (body text NOT NULL);\n",
    );
    let (code, report) = proj.run_json(&["--no-cache"]);
    assert_eq!(code, Some(1), "{report:#}");
    // Only the new table is reported; the seven frozen findings stay baselined.
    let notes = "sql:public.notes @ db/migrations/004_notes.sql:1";
    assert_eq!(
        findings(&report),
        expected(&[
            ("data.primary_key", &[notes]),
            ("data.rls_enabled", &[notes]),
            ("data.rls_has_policy", &[notes]),
            ("data.tenant_column", &[notes]),
        ])
    );
    let verdict = |rule: &str| {
        report["verdicts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["rule"] == rule)
            .unwrap()
            .clone()
    };
    assert_eq!(verdict("data.primary_key")["status"], "FAIL");
    assert_eq!(
        verdict("data.primary_key")["findings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(verdict("data.foreign_key_indexed")["status"], "BASELINED");
    assert_eq!(report["baselined_findings"], 7);
}

#[test]
fn sarif_report_is_valid_and_carries_the_findings() {
    let proj = Project::new("sarif");
    let out = proj.siv(&["--format", "sarif", "run", "--static", "--no-cache"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_valid_sarif(&doc);
    let run0 = &doc["runs"][0];
    let rules = run0["tool"]["driver"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 5);
    let results = run0["results"].as_array().unwrap();
    assert_eq!(results.len(), 7, "{results:?}");
    let mut ids: Vec<&str> = results
        .iter()
        .map(|r| r["ruleId"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        [
            "data.foreign_key_indexed",
            "data.primary_key",
            "data.rls_enabled",
            "data.rls_enabled",
            "data.rls_has_policy",
            "data.tenant_column",
            "data.tenant_column",
        ]
    );
    let r = results
        .iter()
        .find(|r| r["ruleId"] == "data.foreign_key_indexed")
        .unwrap();
    let loc = &r["locations"][0]["physicalLocation"];
    assert_eq!(loc["artifactLocation"]["uri"], "db/migrations/001_core.sql");
    assert_eq!(loc["region"]["startLine"], 31);

    // The frozen run is valid SARIF too, with no results.
    let freeze = proj.siv(&["baseline", "freeze"]);
    assert_eq!(freeze.status.code(), Some(0));
    let out = proj.siv(&["--format", "sarif", "run", "--static", "--no-cache"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_valid_sarif(&doc);
}

#[test]
fn the_example_project_passes_strict_verification() {
    let proj = Project::new("verify");
    let out = proj.siv(&["verify", "--strict"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn directory_target_subdir_preserves_single_scope_sql_replay_cache_and_failure_state() {
    use siv_store::FactStore;

    let proj = Project::new("dir_target_subdir");
    // Move migrations 002 and 003 into a subdirectory named `target/` under the single configured
    // `targets = ["db/migrations"]` scope without changing `siv/runtime.toml`.
    fs::create_dir_all(proj.root.join("db/migrations/target")).unwrap();
    fs::rename(
        proj.root.join("db/migrations/002_billing_and_audit.sql"),
        proj.root
            .join("db/migrations/target/002_billing_and_audit.sql"),
    )
    .unwrap();
    fs::rename(
        proj.root.join("db/migrations/003_indexes_and_rls.sql"),
        proj.root
            .join("db/migrations/target/003_indexes_and_rls.sql"),
    )
    .unwrap();

    // 1. Cold cached run, warm cached run, and `--no-cache` run must all replay the full single
    //    schema (`001` + `target/002` + `target/003`) with identical entity/relation counts and
    //    exact evaluated coverage (no silent drop to 30/42, no need to split `targets`).
    for extra in [&[][..], &[][..], &["--no-cache"][..]] {
        let (code, report) = proj.run_json(extra);
        assert_eq!(code, Some(1), "extra={extra:?} report={report:#}");
        let evaluated = |rule: &str| {
            report["verdicts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["rule"] == rule)
                .unwrap()["entities_evaluated"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(evaluated("data.tenant_column"), 6);
        assert_eq!(evaluated("data.rls_enabled"), 6);
        assert_eq!(evaluated("data.rls_has_policy"), 6);
        assert_eq!(evaluated("data.primary_key"), 8);
        assert_eq!(evaluated("data.foreign_key_indexed"), 6);
        assert_eq!(
            findings(&report),
            expected(&[
                (
                    "data.tenant_column",
                    &[
                        "sql:public.projects @ db/migrations/target/003_indexes_and_rls.sql:14",
                        "sql:public.tasks @ db/migrations/target/003_indexes_and_rls.sql:19",
                    ],
                ),
                (
                    "data.rls_enabled",
                    &[
                        "sql:public.api_keys @ db/migrations/target/003_indexes_and_rls.sql:27",
                        "sql:public.invoices @ db/migrations/target/002_billing_and_audit.sql:1",
                    ],
                ),
                (
                    "data.rls_has_policy",
                    &["sql:public.audit_log @ db/migrations/target/003_indexes_and_rls.sql:33"],
                ),
                (
                    "data.primary_key",
                    &["sql:public.audit_log @ db/migrations/target/003_indexes_and_rls.sql:33"],
                ),
                (
                    "data.foreign_key_indexed",
                    &["sql:public.tasks#fk:tasks_project_id_fkey @ db/migrations/001_core.sql:31"],
                ),
            ])
        );
    }

    let db_path = FactStore::default_db_path(&proj.root);
    let full_stats = FactStore::open(&db_path).unwrap().stats().unwrap();
    assert_eq!(full_stats.total_entities, 62);
    assert_eq!(full_stats.total_relations, 84);

    // 2. A failed SQL extraction inside `db/migrations/target/` must exit 3 and leave the full
    //    committed SQLite inventory intact (never reduced or wiped).
    proj.write(
        "db/migrations/target/002_billing_and_audit.sql",
        "CREATE TABLE broken (id bigint NOT NULL;\n",
    );
    let failed = proj.siv(&["run", "--static"]);
    assert_eq!(failed.status.code(), Some(3), "{failed:?}");
    let after_fail_stats = FactStore::open(&db_path).unwrap().stats().unwrap();
    assert_eq!(after_fail_stats, full_stats);
}
