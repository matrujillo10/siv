//! The `siv-stdlib-infra` starter ruleset (`stdlib/rulesets/infra`), its binder preset
//! (`stdlib/presets/infra`) and the example consumer (`stdlib/examples/infra`) through the real
//! host, over the facts of `siv-extract-k8s` (`stdlib/k8s`): L2 certification, the exact findings
//! on the example's intentional violations, a documented exception, rule parameters, monotonic
//! baselines (ADR-013) and SARIF.
//!
//! The example's `siv/deps.toml` points at its siblings by relative path, so each test copies the
//! four packages into a scratch `stdlib/` tree with the same layout.

mod common;

use common::assert_valid_sarif;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const RULES: [&str; 6] = [
    "infra.no_privileged_containers",
    "infra.run_as_non_root",
    "infra.images_pinned",
    "infra.resources_set",
    "infra.serving_workloads_have_readiness_probe",
    "infra.services_select_workloads",
];

fn siv_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siv"))
}

fn repo_stdlib() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../stdlib")
        .canonicalize()
        .unwrap()
}

/// Directory holding `siv-extract-k8s`: next to `siv` in the target directory. `cargo test
/// --workspace` builds it; running only `-p siv-cli` does not, so build it then.
fn extractor_dir() -> PathBuf {
    let dir = siv_bin().parent().unwrap().to_path_buf();
    if !dir.join("siv-extract-k8s").is_file() {
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(["build", "--locked", "-p", "siv-extract-k8s"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("failed to run cargo build -p siv-extract-k8s");
        assert!(status.success(), "cannot build siv-extract-k8s");
    }
    assert!(
        dir.join("siv-extract-k8s").is_file(),
        "siv-extract-k8s not found in {}",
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
        if e.file_name() == ".siv" {
            continue;
        }
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            fs::copy(e.path(), target).unwrap();
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("siv_stdlib_infra_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A scratch `stdlib/` tree holding the extractor, the ruleset, the preset and the example.
struct Fx {
    root: PathBuf,
    /// The example consumer project inside the scratch tree.
    proj: PathBuf,
}

impl Fx {
    fn new(name: &str) -> Fx {
        let root = scratch(name);
        let src = repo_stdlib();
        for rel in ["k8s", "rulesets/infra", "presets/infra", "examples/infra"] {
            copy_dir(&src.join(rel), &root.join("stdlib").join(rel));
        }
        let proj = root.join("stdlib/examples/infra");
        Fx { root, proj }
    }

    /// `siv --project <proj> <args>`: (exit code, stdout, stderr).
    fn siv(&self, args: &[&str]) -> (Option<i32>, String, String) {
        siv_in(&self.proj, args)
    }

    /// `siv run --static --no-cache` with `--format json`: (exit code, report).
    fn report(&self, extra: &[&str]) -> (Option<i32>, Value) {
        let mut args = vec!["--format", "json", "run", "--static", "--no-cache"];
        args.extend_from_slice(extra);
        let (code, stdout, stderr) = self.siv(&args);
        let v = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {stdout}\n{stderr}"));
        (code, v)
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.proj.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn ruleset_with(&self, from: &str, to: &str) {
        let path = self.proj.join("siv/ruleset.siv");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "{from} not in\n{text}");
        fs::write(path, text.replace(from, to)).unwrap();
    }
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn siv_in(proj: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap()])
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

fn verdict<'a>(report: &'a Value, rule: &str) -> &'a Value {
    report["verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["rule"] == rule)
        .unwrap_or_else(|| panic!("no verdict for {rule} in {report:#}"))
}

/// `(file:line, tuple joined by " | ")` of every blocking finding of `rule`.
fn findings(report: &Value, rule: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = verdict(report, rule)["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let tuple: Vec<&str> = f["tuple"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t.as_str().unwrap())
                .collect();
            (
                format!("{}:{}", f["source_file"].as_str().unwrap(), f["line"]),
                tuple.join(" | "),
            )
        })
        .collect();
    out.sort();
    out
}

fn pair(loc: &str, tuple: &str) -> (String, String) {
    (loc.to_string(), tuple.to_string())
}

// The ids of the example's containers.
const WEB: &str = "k8s:shop/Deployment/storefront/container/web";
const REPORT: &str = "k8s:shop/CronJob/nightly-report/container/report";
const NODE_AGENT: &str = "k8s:shop/DaemonSet/node-agent/container/node-agent";

// ---------------------------------------------------------------------------
// L2 certification of the ruleset package
// ---------------------------------------------------------------------------

#[test]
fn the_infra_ruleset_is_l2_certified() {
    // Certification writes scratch data: run it on a copy, never inside the repository.
    let fx = Fx::new("l2");
    let pkg = fx.root.join("stdlib/rulesets/infra");
    let (code, stdout, stderr) = siv_in(&fx.root, &["test-l2", pkg.to_str().unwrap()]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("L2 CERTIFIED"), "{stdout}");
    assert_eq!(stdout.matches("[scenario PASS]").count(), 18, "{stdout}");
    assert!(!stdout.contains("[scenario FAIL]"), "{stdout}");
    for rule in RULES {
        assert!(
            stdout.contains(&format!("[backend PASS] declarative:{rule} ")),
            "{rule}: {stdout}"
        );
    }
}

/// An `expect fail` scenario only says that *some* rule of the package fails. Attribute each one:
/// with the package reduced to a single rule, the scenarios that still fail to fail are exactly
/// the negatives written for the other rules, and no positive scenario ever fails.
#[test]
fn every_negative_scenario_violates_exactly_the_rule_it_was_written_for() {
    let negatives_of: [(&str, &[&str]); 6] = [
        (
            "no_privileged_containers",
            &["privileged_container", "privilege_escalation_allowed"],
        ),
        (
            "run_as_non_root",
            &[
                "runs_as_root_by_default",
                "uid_zero_contradicts_run_as_non_root",
                "root_user_without_flag",
            ],
        ),
        ("images_pinned", &["latest_image"]),
        (
            "resources_set",
            &[
                "missing_memory_limit",
                "missing_cpu_request",
                "missing_memory_request",
            ],
        ),
        (
            "serving_workloads_have_readiness_probe",
            &["serving_container_without_readiness_probe"],
        ),
        ("services_select_workloads", &["service_selects_nothing"]),
    ];
    let all_negatives: BTreeSet<&str> = negatives_of
        .iter()
        .flat_map(|(_, n)| n.iter().copied())
        .collect();
    assert_eq!(all_negatives.len(), 11);

    for (rule, own) in negatives_of {
        let fx = Fx::new(&format!("attr_{rule}"));
        let pkg = fx.root.join("stdlib/rulesets/infra");
        let manifest = pkg.join("siv.ruleset.toml");
        let text = fs::read_to_string(&manifest).unwrap();
        let start = text.find("rules = [").unwrap();
        fs::write(
            &manifest,
            format!("{}rules = [\"rules/{rule}.siv\"]\n", &text[..start]),
        )
        .unwrap();
        let (_, stdout, stderr) = siv_in(&fx.root, &["test-l2", pkg.to_str().unwrap()]);
        let failed: BTreeSet<String> = stdout
            .lines()
            .filter_map(|l| l.trim().strip_prefix("[scenario FAIL] negative/"))
            .map(|l| l.split(' ').next().unwrap().to_string())
            .collect();
        let expected: BTreeSet<String> = all_negatives
            .iter()
            .filter(|n| !own.contains(n))
            .map(|n| n.to_string())
            .collect();
        assert_eq!(
            failed, expected,
            "{rule}: its own negatives must fail it and no other must\n{stdout}\n{stderr}"
        );
        assert!(!stdout.contains("[scenario FAIL] positive/"), "{stdout}");
    }
}

// ---------------------------------------------------------------------------
// The example project
// ---------------------------------------------------------------------------

#[test]
fn the_example_verifies_strictly_and_its_rules_file_is_current() {
    let fx = Fx::new("verify");
    let (code, stdout, stderr) = fx.siv(&["verify", "--strict"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("rules=6"), "{stdout}");
    let (code, stdout, stderr) = fx.siv(&["emit-rules", "--check"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
}

#[test]
fn the_example_reports_exactly_its_intentional_violations() {
    let fx = Fx::new("run");
    let (code, report) = fx.report(&[]);
    assert_eq!(code, Some(1), "{report:#}");
    assert_eq!(report["total_invariants"], 6);
    assert_eq!(report["failed"], 6);
    assert_eq!(report["errors"], 0);
    assert_eq!(report["no_evidence"], 0);

    // The privileged `node-agent` is waived by the exception in siv/exceptions.siv, so the rule
    // evaluates 4 of the 5 containers; the finding is the unhardened storefront container.
    let r = "infra.no_privileged_containers";
    assert_eq!(
        findings(&report, r),
        vec![pair("deploy/k8s/storefront/deployment.yaml:31", WEB)]
    );
    assert_eq!(verdict(&report, r)["entities_evaluated"], 4);

    let r = "infra.run_as_non_root";
    assert_eq!(
        findings(&report, r),
        vec![pair("deploy/k8s/jobs/nightly-report.yaml:25", REPORT)]
    );
    assert_eq!(verdict(&report, r)["entities_evaluated"], 5);

    // `require_digest: true` in siv/ruleset.siv: a fixed tag is not enough.
    let r = "infra.images_pinned";
    assert_eq!(
        findings(&report, r),
        vec![
            pair("deploy/k8s/jobs/nightly-report.yaml:25", REPORT),
            pair("deploy/k8s/storefront/deployment.yaml:31", WEB),
        ]
    );

    let r = "infra.resources_set";
    assert_eq!(
        findings(&report, r),
        vec![pair("deploy/k8s/storefront/deployment.yaml:31", WEB)]
    );

    // (workload, container) tuple, through `k8s.Service.selects` and `k8s.Workload.has_container`.
    // payments-api passes (its init container is not "serving"); node-agent and the CronJob are
    // selected by no Service.
    let r = "infra.serving_workloads_have_readiness_probe";
    assert_eq!(
        findings(&report, r),
        vec![pair(
            "deploy/k8s/storefront/deployment.yaml:6",
            &format!("k8s:shop/Deployment/storefront | {WEB}")
        )]
    );
    assert_eq!(verdict(&report, r)["entities_evaluated"], 2);

    // payments-metrics selects `payments-metrics-exporter`, which no workload carries.
    let r = "infra.services_select_workloads";
    assert_eq!(
        findings(&report, r),
        vec![pair(
            "deploy/k8s/payments/service.yaml:15",
            "k8s:shop/Service/payments-metrics"
        )]
    );
    assert_eq!(verdict(&report, r)["entities_evaluated"], 3);

    // The declared blind spots of the extractor travel with every rule that reads its facts.
    assert_eq!(report["extractors"][0]["name"], "k8s");
    assert_eq!(
        report["extractors"][0]["blind_spots"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    for rule in RULES {
        assert_eq!(verdict(&report, rule)["l2_tier"], "declarative_exact");
        assert_eq!(verdict(&report, rule)["extractors"][0], "k8s");
    }
}

#[test]
fn without_the_exception_the_privileged_node_agent_is_a_finding() {
    let fx = Fx::new("no_exception");
    fs::remove_file(fx.proj.join("siv/exceptions.siv")).unwrap();
    let (code, report) = fx.report(&[]);
    assert_eq!(code, Some(1));
    let r = "infra.no_privileged_containers";
    assert_eq!(
        findings(&report, r),
        vec![
            pair("deploy/k8s/platform/node-agent.yaml:28", NODE_AGENT),
            pair("deploy/k8s/storefront/deployment.yaml:31", WEB),
        ]
    );
    assert_eq!(verdict(&report, r)["entities_evaluated"], 5);
}

#[test]
fn rule_parameters_change_what_the_example_reports() {
    // require_digest: false (the default): only images that float fail; both tagged images pass.
    let fx = Fx::new("param_digest");
    fx.ruleset_with(
        "infra.images_pinned(require_digest: true)",
        "infra.images_pinned",
    );
    let (_, report) = fx.report(&[]);
    assert_eq!(verdict(&report, "infra.images_pinned")["status"], "PASS");

    // require_cpu_limit: true: every container without `limits.cpu` joins the finding on `web`.
    let fx = Fx::new("param_cpu");
    fx.ruleset_with(
        "infra.resources_set",
        "infra.resources_set(require_cpu_limit: true)",
    );
    let (_, report) = fx.report(&[]);
    let ids: Vec<String> = findings(&report, "infra.resources_set")
        .into_iter()
        .map(|(_, t)| t)
        .collect();
    assert_eq!(
        ids,
        vec![
            "k8s:shop/CronJob/nightly-report/container/report".to_string(),
            "k8s:shop/Deployment/payments-api/init/migrate".to_string(),
            "k8s:shop/DaemonSet/node-agent/container/node-agent".to_string(),
            "k8s:shop/Deployment/storefront/container/web".to_string(),
        ]
    );

    // forbid_privilege_escalation: false: only `privileged` is judged; `web` leaves the default
    // allowPrivilegeEscalation (true) alone and no longer fails.
    let fx = Fx::new("param_escalation");
    fx.ruleset_with(
        "infra.no_privileged_containers",
        "infra.no_privileged_containers(forbid_privilege_escalation: false)",
    );
    let (_, report) = fx.report(&[]);
    assert_eq!(
        verdict(&report, "infra.no_privileged_containers")["status"],
        "PASS"
    );
}

// ---------------------------------------------------------------------------
// Monotonic baselines and SARIF
// ---------------------------------------------------------------------------

#[test]
fn freezing_a_baseline_makes_the_example_pass_and_a_new_violation_still_fails() {
    let fx = Fx::new("baseline");
    let (code, report) = fx.report(&[]);
    assert_eq!(code, Some(1), "{report:#}");
    let blocking: usize = RULES
        .iter()
        .map(|r| verdict(&report, r)["findings"].as_array().unwrap().len())
        .sum();
    assert_eq!(blocking, 7);

    let (code, stdout, stderr) = fx.siv(&["baseline", "freeze"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    for rule in RULES {
        assert!(
            fx.proj.join(format!("siv/baselines/{rule}.json")).is_file(),
            "{rule}: {stdout}"
        );
    }

    // Every rule is BASELINED: exit 0, the violations stay visible, nothing is blocking. With
    // `--strict-coverage` the run also proves each rule evaluated entities, so the preset's
    // qualified relation names (`k8s.Service.selects`, ...) really bound.
    let (code, report) = fx.report(&["--strict-coverage"]);
    assert_eq!(code, Some(0), "{report:#}");
    assert_eq!(report["baselined"], 6);
    assert_eq!(report["baselined_findings"], 7);
    assert_eq!(report["failed"], 0);
    for rule in RULES {
        assert_eq!(verdict(&report, rule)["status"], "BASELINED", "{rule}");
    }
    let (code, stdout, _) = fx.siv(&["run", "--static", "--no-cache"]);
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        stdout.contains("[BASELINED] infra.images_pinned"),
        "{stdout}"
    );

    // A new violation is a blocking FAIL; the old ones stay baselined.
    fx.write(
        "deploy/k8s/jobs/cleanup.yaml",
        "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: cleanup\n  namespace: shop\nspec:\n  template:\n    spec:\n      restartPolicy: Never\n      securityContext:\n        runAsNonRoot: true\n        runAsUser: 10001\n      containers:\n        - name: cleanup\n          image: registry.example.com/shop/cleanup:latest\n          securityContext:\n            allowPrivilegeEscalation: false\n          resources:\n            requests: {cpu: 50m, memory: 64Mi}\n            limits: {memory: 128Mi}\n",
    );
    let (code, report) = fx.report(&[]);
    assert_eq!(code, Some(1), "{report:#}");
    let v = verdict(&report, "infra.images_pinned");
    assert_eq!(v["status"], "FAIL");
    assert_eq!(
        findings(&report, "infra.images_pinned"),
        vec![pair(
            "deploy/k8s/jobs/cleanup.yaml:14",
            "k8s:shop/Job/cleanup/container/cleanup"
        )]
    );
    assert_eq!(v["baselined_findings"].as_array().unwrap().len(), 2);
    assert_eq!(report["failed"], 1);
    assert_eq!(report["baselined"], 5);
}

#[test]
fn sarif_output_is_valid_and_carries_every_finding() {
    let fx = Fx::new("sarif");
    let (code, stdout, stderr) = fx.siv(&["--format", "sarif", "run", "--static", "--no-cache"]);
    assert_eq!(code, Some(1), "{stdout}\n{stderr}");
    let doc: Value = serde_json::from_str(&stdout).unwrap();
    assert_valid_sarif(&doc);

    let run = &doc["runs"][0];
    let rule_ids: BTreeSet<&str> = run["tool"]["driver"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(rule_ids, RULES.iter().copied().collect::<BTreeSet<_>>());
    let results = run["results"].as_array().unwrap();
    assert_eq!(results.len(), 7, "{results:#?}");
    assert!(results.iter().all(|r| r["level"] == "error"));
    let mut located: Vec<(String, i64)> = results
        .iter()
        .map(|r| {
            let loc = &r["locations"][0]["physicalLocation"];
            (
                loc["artifactLocation"]["uri"].as_str().unwrap().to_string(),
                loc["region"]["startLine"].as_i64().unwrap(),
            )
        })
        .collect();
    located.sort();
    located.dedup();
    assert_eq!(
        located,
        vec![
            ("deploy/k8s/jobs/nightly-report.yaml".to_string(), 25),
            ("deploy/k8s/payments/service.yaml".to_string(), 15),
            ("deploy/k8s/storefront/deployment.yaml".to_string(), 6),
            ("deploy/k8s/storefront/deployment.yaml".to_string(), 31),
        ]
    );
    assert_eq!(run["properties"]["siv"]["extractors"][0]["name"], "k8s");

    // After `siv baseline freeze` the same log is still valid and the run passes.
    assert_eq!(fx.siv(&["baseline", "freeze"]).0, Some(0));
    let (code, stdout, stderr) = fx.siv(&["--format", "sarif", "run", "--static", "--no-cache"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert_valid_sarif(&serde_json::from_str(&stdout).unwrap());
}
