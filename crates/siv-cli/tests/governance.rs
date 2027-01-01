//! Black-box governance checks. No GitHub access or credentials are needed.
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Repo {
    fn new(label: &str) -> Self {
        let r = Self(
            std::env::temp_dir().join(format!("siv-cli-govern-{label}-{}", std::process::id())),
        );
        fs::create_dir(&r.0).unwrap();
        r.git(&["init", "-q", "-b", "main"]);
        r.git(&["commit", "-qm", "blank", "--allow-empty"]);
        r.cli(&["init"], 0);
        r
    }
    fn file(&self, name: &str, content: &str) {
        let p = self.0.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
    fn commit(&self) {
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "snapshot"]);
    }
    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_siv"));
        c.current_dir(&self.0)
            .env_remove("GITHUB_EVENT_NAME")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN");
        c
    }
    fn cli(&self, args: &[&str], code: i32) -> Value {
        checked(
            self.command()
                .args(["--format", "json"])
                .args(args)
                .output()
                .unwrap(),
            code,
        )
    }
    fn evaluate(&self) -> Value {
        self.cli(&["govern", "evaluate", "--against", "HEAD"], 0)
    }
    fn package(&self) {
        // Package-only governance fixtures intentionally evaluate an empty domain.
        self.file(
            "siv/ingest/manual.siv",
            "metamodel M { entity T { name: String } }",
        );
        self.file("siv/deps.toml", "[rulesets]\nsecurity = {path='../pkg'}\n");
        self.file(
            "siv/ruleset.siv",
            "ruleset p { use app.first use app.second }",
        );
        self.file("pkg/siv.ruleset.toml","[package]\nname='other-name'\nversion='1.0.0'\n[ruleset]\nrules=['first.siv','second.siv']\n");
        self.file(
            "pkg/metamodel.siv",
            "metamodel M { entity T { name: String } }",
        );
        self.rule("first", "!=", "bad");
        self.rule("second", "!=", "forbidden");
        self.file(
            "pkg/l2/scenarios/bad.siv",
            r#"scenario bad on M expect { app.first: fail } { T t { name: "bad" } }"#,
        );
    }
    fn rule(&self, rule: &str, op: &str, value: &str) {
        self.file(
            &format!("pkg/{rule}.siv"),
            &format!(
                r#"rule app.{rule} on M {{
            allow baseline
            summary "check name" docs "./rule.md"
            invariant {{ for t: T assert t.name {op} "{value}" }}
        }}"#
            ),
        );
    }
}
fn checked(out: Output, code: i32) -> Value {
    let body = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(code),
        "{body}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_str(&body).unwrap()
}

#[test]
fn prohibition_migration_reads_the_intermediate_ordinary_assertion() {
    for (label, guard) in [("guarded", "when t.bad"), ("total", "")] {
        let r = Repo::new(label);
        r.package();
        r.file("siv/ruleset.siv", "ruleset p { use app.first }");
        let mm = "metamodel M { entity T { bad: Bool } }";
        r.file("pkg/metamodel.siv", mm);
        r.file("siv/ingest/manual.siv", mm);
        r.file(
            "pkg/siv.ruleset.toml",
            "[package]\nname='other-name'\nversion='1.0.0'\n[ruleset]\nrules=['first.siv']\n",
        );
        r.file(
            "pkg/l2/scenarios/bad.siv",
            "scenario bad on M expect { app.first: fail } { T t { bad: true } }",
        );
        let rule = |prefix: &str, body: &str| {
            format!(
                r#"{prefix}rule app.first on M {{ summary "ban" docs "./rule.md" invariant {{ for t: T {guard} {body} }} }}"#
            )
        };
        r.file("pkg/first.siv", &rule("", "assert false"));
        r.commit();
        r.file("pkg/first.siv", &rule("prohibition ", ""));
        let report = r.cli(&["govern", "evaluate", "--against", "HEAD", "--l1"], 0);
        assert_eq!(report["complete"], true, "{report}");
        assert_eq!(report["validation_exit_code"], 0, "{report}");
        assert_eq!(report["status"], "PASSED", "{report}");
    }
}

#[test]
fn bootstrap_and_local_enforcement_are_distinct_from_ci_authorization() {
    let r = Repo::new("bootstrap");
    let v = r.cli(
        &[
            "govern",
            "--against",
            "HEAD",
            "--report",
            "governance-report.json",
        ],
        0,
    );
    assert_eq!(v["status"], "PENDING_APPROVAL");
    assert_eq!(v["requests"][0]["operation"], "governance_changes");
    assert_eq!(v["requests"][0]["policy"]["mode"], "explicit");
    assert_eq!(
        r.cli(&["run", "--govern", "--against", "HEAD"], 1)["validation"]["exit_code"],
        0
    );
    let args = [
        "govern",
        "authorize",
        "governance-report.json",
        "--repository",
        "org/repo",
        "--pr",
        "4",
    ];
    assert_eq!(r.cli(&args, 2)["status"], "INCONCLUSIVE");
    assert_eq!(
        r.cli(&[&args[..], &["--mode", "audit"]].concat(), 0)["status"],
        "INCONCLUSIVE"
    );
    assert!(!r.0.join(".siv/cache/facts.db").exists());
    r.cli(&["init", "--ci", "github"], 0);
    let file = ".github/workflows/siv-governance-authorize.yml";
    assert!(
        !fs::read_to_string(r.0.join(file))
            .unwrap()
            .contains("actions/checkout")
    );
    r.file(file, "custom");
    r.cli(&["init", "--ci", "github"], 0);
    assert_eq!(fs::read_to_string(r.0.join(file)).unwrap(), "custom");
    r.commit();
    assert_eq!(
        r.cli(&["run", "--govern", "--against", "HEAD"], 0)["status"],
        "PASSED"
    );
    let unavailable = r.cli(&["run", "--govern", "--against", "unavailable"], 2);
    assert_eq!(unavailable["status"], "INCONCLUSIVE");
    assert_eq!(unavailable["exit_code"], 2);
    assert_eq!(unavailable["validation"]["status"], "aborted");
    assert!(unavailable["validation"].get("verdicts").is_none());
    r.file(
        "siv/governance.siv",
        "governance p { governance_changes allow }",
    );
    r.cli(&["govern", "--against", "HEAD"], 3);
}

#[test]
fn unsupported_reference_policy_cannot_silently_bootstrap_a_valid_candidate() {
    let r = Repo::new("unsupported-reference");
    // Simulate a protection mode that this binary no longer understands. Only the
    // committed reference uses it. The working tree already contains the migration.
    let path = "siv/governance.siv";
    r.file(path, "governance p { default { protection retired_mode } }");
    r.commit();
    r.file(path, "governance p { default { protection behavioral } }");
    let v = r.cli(&["govern", "evaluate", "--against", "HEAD"], 3);
    assert_eq!(v["status"], "ERROR", "{v}");
    assert!(
        v["error"]
            .as_str()
            .is_some_and(|e| e.contains("retired_mode")),
        "{v}"
    );

    // With both sides readable the same candidate can be evaluated normally.
    r.commit();
    assert_eq!(r.evaluate()["complete"], true);
}

#[test]
fn original_negative_must_witness_the_exact_rule_and_mutants_are_protected() {
    let r = Repo::new("negative");
    r.package();
    r.file(
        "pkg/l2/scenarios/mutant.siv",
        r#"scenario mutant on M expect { app.first: fail } { T x { name: "bad" } }"#,
    );
    r.commit();
    r.rule("first", "!=", "bad");
    r.rule("second", "!=", "new");
    let v = r.evaluate();
    assert_eq!(v["complete"], true, "{v}");
    assert_eq!(v["requests"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["requests"][0]["rule"], "app.second");
    assert_eq!(
        v["requests"][0]["evidence"]["l2"]["scenarios"]["negative_evidence"],
        false
    );
    r.rule("second", "!=", "forbidden");
    r.rule("first", "!=", "other");
    let v = r.evaluate();
    let cases = &v["requests"][0]["evidence"]["l2"]["scenarios"];
    assert_eq!(cases["negative_evidence"], true, "{v}");
    assert_eq!(cases["losses"].as_object().unwrap().len(), 2);
    r.rule("first", "!=", "bad");
    fs::remove_file(r.0.join("pkg/l2/scenarios/mutant.siv")).unwrap();
    let v = r.evaluate();
    assert!(
        v["affected"][0]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("protected_test_changed")),
        "{v}"
    );
}

#[test]
fn protected_alias_policy_applies_to_changes_including_new_debt() {
    let r = Repo::new("debt");
    r.package();
    r.file(
        "siv/ingest/manual.siv",
        "metamodel raw { entity Thing { name: String } }",
    );
    r.file("siv/binder.siv", "binder p {bind things: raw.Thing as M.T}");
    r.file(
        "siv/governance.siv",
        r#"governance p { ruleset "security" { exceptions deny baselines deny } }"#,
    );
    r.commit();
    let exception = r#"exceptions p {except legacy on app.first for things because "old"}"#;
    r.file("siv/exceptions.siv", exception);
    r.file(
        "siv/governance.siv",
        "governance p { default { exceptions allow } }",
    );
    let v = r.evaluate();
    assert_eq!(v["status"], "DENIED", "{v}");
    assert_eq!(v["requests"].as_array().unwrap().len(), 2);
    r.commit();
    r.file("siv/exceptions.siv",r#"exceptions p {except legacy on app.first for things because "new" metadata {expires = "2020"} comment "today" by "ana" "ok"}"#);
    assert_eq!(r.evaluate()["requests"], json!([]));
    r.file(
        "siv/exceptions.siv",
        &exception.replace("legacy", "renamed"),
    );
    assert_eq!(r.evaluate()["requests"][0]["policy"]["decision"], "ALLOW");
    r.file(
        "siv/deps.toml",
        "[rulesets]\nsecurity={git='https://example.invalid/pkg',rev='main'}",
    );
    let v = r.evaluate();
    assert_eq!(v["complete"], false);
    assert!(
        v["diagnostics"][0]
            .as_str()
            .unwrap()
            .contains("full commit SHA")
    );
}

fn merge_evaluation(r: &Repo, change: impl FnOnce(&Repo)) -> (Command, String, String, String) {
    r.commit();
    let base = r.git(&["rev-parse", "HEAD"]);
    r.git(&["switch", "-qc", "feature"]);
    change(r);
    r.commit();
    let head = r.git(&["rev-parse", "HEAD"]);
    r.git(&["switch", "-q", "main"]);
    r.git(&["merge", "--no-ff", "-qm", "merge", "feature"]);
    let merge = r.git(&["rev-parse", "HEAD"]);
    r.file(
        "event.json",
        &json!({"number":42,"pull_request":{"base":{"sha":base},"head":{"sha":head}}}).to_string(),
    );
    let mut cmd = r.command();
    cmd.args(["govern", "evaluate"])
        .env("GITHUB_EVENT_NAME", "pull_request")
        .env("GITHUB_EVENT_PATH", r.0.join("event.json"))
        .env("GITHUB_REPOSITORY", "org/name")
        .env("GITHUB_SHA", &merge);
    (cmd, base, head, merge)
}

#[test]
fn compares_a_merges_two_parents_and_ignores_uncommitted_verifier_edits() {
    let r = Repo::new("merge");
    let (mut cmd, base, head, merge) = merge_evaluation(&r, |r| {
        r.file(
            "siv/governance.siv",
            "governance p {approvals { mode implicit }}",
        );
    });
    r.file("siv/governance.siv", "invalid syntax");
    let v = checked(cmd.args(["--format", "json"]).output().unwrap(), 0);
    assert_eq!(
        v["context"],
        json!({"pr":42,"repository":"org/name","base_sha":base,"head_sha":head,"merge_sha":merge})
    );
    assert_eq!(v["requests"][0]["policy"]["mode"], "explicit", "{v}");
}

fn extracted_project(label: &str) -> Repo {
    let r = Repo::new(label);
    r.package();
    // Only the configured extractor supplies this project's facts.
    fs::remove_file(r.0.join("siv/ingest/manual.siv")).unwrap();
    r.file(
        "siv/deps.toml",
        "[rulesets]\nsecurity={path='../pkg'}\n[extractors]\nfacts={path='../extractor'}\n",
    );
    r.file(
        "siv/binder.siv",
        "binder p { bind things: raw.Thing as M.T }",
    );
    r.file("siv/runtime.toml", "[extractors.facts]\ntargets=['data']\n");
    r.file(
        "extractor/siv.extractor.toml",
        r#"[package]
name='facts'
version='1.0.0'
[extractor]
dependencies=['../helper.py']
schema='schema.siv'
cache_scope='per_target'
file_patterns=['**/*.jsonl']
command=['python3','extract.py']
"#,
    );
    r.file(
        "extractor/schema.siv",
        "metamodel raw { entity Thing { name: String } }",
    );
    r.file(
        "extractor/extract.py",
        r#"import sys, json
from pathlib import Path
exec(Path('helper.py').read_text())
for target in json.load(sys.stdin)['targets']:
    for path in target['files']:
        for line in Path(path).read_text().splitlines():
            if emit(json.loads(line)):
                print(line)
"#,
    );
    r.file("helper.py", "def emit(fact): return True\n");
    facts(&r, "x");
    r
}
fn facts(r: &Repo, id: &str) {
    let row = |id: &str, name: &str| json!({"kind":"entity","type":"raw.Thing","id":id,"attrs":{"name":name},"source_file":"data/rows.jsonl","line":1});
    r.file(
        "data/rows.jsonl",
        &format!("{}\n{}\n", row(id, "bad"), row("keep", "ok")),
    );
}
#[cfg(unix)]
fn mock_authorizer(
    r: &Repo,
    base: String,
    head: String,
    merge: String,
) -> impl Fn(i32) -> Value + '_ {
    use std::os::unix::fs::PermissionsExt;
    let pull = json!({"number":42,"base":{"repo":{"full_name":"org/name"},"sha":base},
        "head":{"sha":head},"merge_commit_sha":merge,"user":{"id":1,"login":"author"}});
    let decision = json!({"data":{"repository":{"pullRequest":{
        "reviewDecision":"APPROVED","baseRefOid":base,"headRefOid":head}}}});
    r.file(
        "gh",
        &format!(
            r#"#!/bin/sh
case "$*" in
    *repos/org/name/pulls/42) echo '{pull}' ;;
    *graphql*) echo '{decision}' ;;
    *) exit 1 ;;
esac
"#
        ),
    );
    fs::set_permissions(r.0.join("gh"), fs::Permissions::from_mode(0o700)).unwrap();
    move |exit| {
        checked(
            r.command()
                .args([
                    "govern",
                    "authorize",
                    "evaluation.json",
                    "--repository",
                    "org/name",
                    "--pr",
                    "42",
                    "--format",
                    "json",
                ])
                .env("PATH", &r.0)
                .output()
                .unwrap(),
            exit,
        )
    }
}

#[cfg(unix)]
#[test]
fn ci_authorization_requires_consistency_even_on_an_empty_candidate_domain() {
    // Both rules pass on an empty domain. L1 still detects the contradiction.
    let (flag, code, status) = ("--l1", 1, "DENIED");
    let r = Repo::new(flag);
    r.package();
    r.rule("first", "==", "forbidden");
    let (mut cmd, base, head, merge) = merge_evaluation(&r, |r| r.file("README.md", "docs"));
    let options = json!({
        "l1": true,
        "allow_stale": false,
    });
    let plain = r.evaluate();
    assert_eq!(plain["validation_exit_code"], code, "{plain}");
    assert_eq!(plain["validation_options"], options);
    let evaluated = checked(
        cmd.args(["--format", "json", "--report", "evaluation.json"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(evaluated["validation_exit_code"], code, "{evaluated}");
    assert_eq!(evaluated["requests"], json!([]));
    assert_eq!(evaluated["validation_options"], options);
    let result = mock_authorizer(&r, base, head, merge)(code);
    assert_eq!(result["status"], status, "{result}");
    assert_eq!(result["validation_options"], options);
    assert_eq!(result["validation_exit_code"], code);

    let alias = r.cli(&["govern", flag, "--against", "HEAD"], 0);
    assert_eq!(alias["validation_exit_code"], code);
    let combined = r.cli(&["run", "--govern", "--against", "HEAD"], code);
    assert_eq!(combined["validation_options"], options);
    assert_eq!(combined["validation"]["exit_code"], code);
    assert_eq!(combined["validation"]["status"], "completed");
    assert_eq!(combined["exit_code"], code);
}

#[cfg(unix)]
#[test]
fn ci_authorization_enforces_the_compared_run_even_when_a_later_run_passes() {
    let r = extracted_project("ci-validation");
    r.file(
        "siv/runtime.toml",
        "[extractors.facts]\ntargets=['data']\npass_env=['SIV_TEST_DATASET']\n",
    );
    let sample = r#"{"kind":"entity","type":"raw.Thing","id":"keep","attrs":{"name":"ok"},"source_file":"data/rows.jsonl","line":1}"#;
    r.file("extractor/l2/fixtures/ok/input/data/rows.jsonl", sample);
    r.file("extractor/l2/fixtures/ok/expected.facts.jsonl", sample);
    let (mut cmd, base, head, merge) = merge_evaluation(&r, |r| {
        r.file(
            "helper.py",
            "import os\ndef emit(fact): return os.getenv('SIV_TEST_DATASET') != 'subset' or fact['attrs']['name'] == 'ok'\n",
        );
    });
    cmd.env("SIV_TEST_DATASET", "all");
    cmd.args(["--report", "evaluation.json"]);
    assert!(cmd.output().unwrap().status.success());
    let default: Value =
        serde_json::from_slice(&fs::read(r.0.join("evaluation.json")).unwrap()).unwrap();
    assert_eq!(default["validation_exit_code"], 1);
    assert_eq!(default["requests"], json!([]));
    let out = cmd.args(["--l1", "--format", "markdown"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let summary = String::from_utf8_lossy(&out.stdout);
    assert!(summary.contains("Candidate validation · FAIL"));
    assert!(summary.contains("L1: true"));
    let mut report: Value =
        serde_json::from_slice(&fs::read(r.0.join("evaluation.json")).unwrap()).unwrap();
    assert_eq!(report["requests"], json!([]), "{report}");
    assert_eq!(report["validation_exit_code"], 1);

    // Same revision, different job environment. Its success cannot replace the merge verdict.
    checked(
        r.command()
            .args(["run", "--format", "json"])
            .env("SIV_TEST_DATASET", "subset")
            .output()
            .unwrap(),
        0,
    );
    let authorize = mock_authorizer(&r, base, head, merge);
    let result = authorize(1);
    assert_eq!(result["status"], "DENIED", "{result}");
    assert_eq!(result["validation_exit_code"], 1);
    assert_eq!(
        result["validation_options"],
        json!({"l1": true, "allow_stale": false})
    );

    let mut missing_options = report.clone();
    missing_options
        .as_object_mut()
        .unwrap()
        .remove("validation_options");
    r.file("evaluation.json", &missing_options.to_string());
    assert_eq!(authorize(3)["status"], "ERROR");

    report
        .as_object_mut()
        .unwrap()
        .remove("validation_exit_code");
    r.file("evaluation.json", &report.to_string());
    assert_eq!(authorize(2)["status"], "INCONCLUSIVE");
}

#[test]
fn a_qualified_binding_keeps_its_producer_in_the_governance_graph() {
    let r = extracted_project("qualified-input");
    r.file(
        "siv/binder.siv",
        "binder p { bind things: facts.raw.Thing as M.T }",
    );
    r.file(
        "siv/governance.siv",
        "governance p { default { protection strict } }",
    );
    r.commit();
    // No facts change. Strict protection must still see the producer edit.
    r.file("helper.py", "def emit(fact): return True  # edited\n");
    let v = r.evaluate();
    assert_eq!(v["status"], "PENDING_APPROVAL", "{v}");
    assert!(
        v["requests"].as_array().unwrap().iter().any(|q| {
            q["rule"] == "app.first" && q["change"]["extractor:facts"]["before"].is_string()
        }),
        "{v}"
    );
}

#[test]
fn helper_change_invalidates_cache_and_cannot_hide_an_application_violation() {
    let r = extracted_project("helper");
    r.commit();
    facts(&r, "replacement");
    let v = r.evaluate();
    assert_eq!(v["requests"], json!([]), "{v}");
    r.cli(&["run"], 1);
    r.file(
        "helper.py",
        "def emit(fact): return fact['attrs']['name'] != 'bad'\n",
    );
    r.cli(&["run"], 0);
    let v = r.evaluate();
    assert_eq!(v["complete"], true, "{v}");
    let weakened = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["rule"] == "app.first" && q["operation"] == "verifier_weakening")
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(weakened["evidence"]["violations_lost"]["count"], 1, "{v}");
    assert_eq!(weakened["evidence"]["coverage_lost"]["count"], 1, "{v}");
    let example = &v["affected"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["rule"] == "app.first")
        .unwrap()["lost_examples"][0];
    assert_eq!(
        example["fingerprint"], weakened["evidence"]["violations_lost"]["sample"][0],
        "{v}"
    );
    assert!(example["source_file"].is_string(), "{v}");
    assert!(example["entity_id"].is_string(), "{v}");
}
#[test]
fn strict_review_distinguishes_permission_from_a_grant_of_debt() {
    let r = Repo::new("permission");
    r.package();
    r.file(
        "siv/governance.siv",
        r#"governance p { default { protection strict } ruleset "security" { baselines deny } }"#,
    );
    let path = "pkg/first.siv";
    let eligible = fs::read_to_string(r.0.join(path)).unwrap();
    let original = eligible.replace("allow baseline", "");
    r.file(path, &original);
    r.commit();

    for rule in [&eligible, &original] {
        r.file(path, rule);
        let doc = r.evaluate();
        assert_eq!(doc["status"], "PENDING_APPROVAL", "{doc}");
        let requests = doc["requests"].as_array().unwrap();
        assert_eq!(requests.len(), 1, "{doc}");
        assert_eq!(requests[0]["operation"], "verifier_weakening", "{doc}");
        assert!(
            requests[0]["change"]["baseline_permission"]["before"].is_string(),
            "{doc}"
        );
        r.commit();
    }
    // Reformatting alone has no policy impact.
    r.file(path, &format!("\n{original}\n"));
    assert_eq!(r.evaluate()["requests"], json!([]));
}

#[test]
fn newly_accepted_debt_is_governed_even_when_the_rule_does_not_change() {
    let r = extracted_project("baselines");
    r.file(
        "siv/governance.siv",
        "governance p { ruleset \"security\" { baselines deny } }",
    );
    r.commit();
    let freeze = r
        .command()
        .args(["baseline", "freeze", "--rule", "app.first"])
        .output()
        .unwrap();
    assert!(freeze.status.success(), "{freeze:?}");
    let v = r.evaluate();
    assert_eq!(v["status"], "DENIED", "{v}");
    assert_eq!(v["requests"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["requests"][0]["operation"], "baselines");
    assert_eq!(v["requests"][0]["evidence"]["accepted"]["count"], 1);
}

#[test]
fn changing_the_kind_of_baseline_grant_requires_policy_review_on_the_same_identity() {
    let r = extracted_project("measurement-transition");
    r.file(
        "siv/governance.siv",
        r#"governance p { ruleset "security" { baselines deny } }"#,
    );
    r.file(
        "pkg/metamodel.siv",
        "metamodel M { entity T { name: String n: Int m: Int } }",
    );
    r.file(
        "extractor/schema.siv",
        "metamodel raw { entity Thing { name: String n: Int m: Int } }",
    );
    r.file("data/rows.jsonl",r#"{"kind":"entity","type":"raw.Thing","id":"same","attrs":{"name":"bad","n":15,"m":9},"source_file":"data/rows.jsonl","line":1}"#);
    r.cli(&["baseline", "freeze", "--rule", "app.first"], 0);
    let baseline = r.0.join("siv/baselines/app.first.json");
    let rule = fs::read_to_string(r.0.join("pkg/first.siv")).unwrap();
    let initial: Value = serde_json::from_slice(&fs::read(&baseline).unwrap()).unwrap();
    let fingerprint = initial["entries"][0]["fingerprint"].clone();
    r.commit();
    for condition in [" when t.n <= baseline.t.n", " when t.m <= baseline.t.m", ""] {
        r.file(
            "pkg/first.siv",
            &rule.replace("allow baseline", &format!("allow baseline{condition}")),
        );
        // Author changes and explicit re-freeze are submitted together.
        fs::remove_file(&baseline).unwrap();
        r.cli(&["baseline", "freeze", "--rule", "app.first"], 0);
        let check = r.cli(&["baseline", "check", "--against", "HEAD"], 1);
        let change = &check["grown"][0];
        assert_eq!(change["added"], json!([]));
        assert_eq!(change["reconfigured"][0]["fingerprint"], fingerprint);
        let review = r.evaluate();
        assert_eq!(review["status"], "DENIED", "{review}");
        let request = review["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["operation"] == "baselines")
            .unwrap();
        assert_eq!(request["evidence"]["accepted"]["count"], 1);
        r.commit();
        let after = r.evaluate();
        assert!(
            after["requests"]
                .as_array()
                .unwrap()
                .iter()
                .all(|q| q["operation"] != "baselines"),
            "{after}"
        );
    }
}

#[test]
fn governed_legacy_baseline_can_be_removed_but_reauthorization_is_reviewed() {
    let r = extracted_project("legacy-debt");
    r.file(
        "siv/governance.siv",
        r#"governance p { ruleset "security" { baselines deny } }"#,
    );
    r.cli(&["baseline", "freeze", "--rule", "app.first"], 0);
    let path = r.0.join("siv/baselines/app.first.json");
    let legacy = fs::read_to_string(&path).unwrap();
    let permitted = fs::read_to_string(r.0.join("pkg/first.siv")).unwrap();
    r.file("pkg/first.siv", &permitted.replace("allow baseline", ""));
    r.commit();

    // Permission cannot be inferred from the presence of a committed file.
    r.cli(&["run"], 3);
    let broken = r.evaluate();
    assert_eq!(broken["complete"], false, "{broken}");
    assert!(
        broken.to_string().contains("candidate execution"),
        "{broken}"
    );

    // Removing the stale file makes ordinary validation actionable again.
    fs::remove_file(&path).unwrap();
    let repair = r.evaluate();
    let warns = |doc: &serde_json::Value| {
        doc["diagnostics"].as_array().unwrap().iter().any(|d| {
            d.as_str().is_some_and(|s| {
                s.contains("reference: ignored siv/baselines/app.first.json")
                    && s.contains("allow baseline")
            })
        })
    };
    assert!(warns(&repair), "{repair}");
    assert_eq!(repair["complete"], true, "{repair}");
    assert_eq!(repair["validation_exit_code"], 1, "{repair}");
    assert!(
        repair["requests"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["operation"] != "baselines")
    );

    // Restoring the permission activates previously unauthorized debt.
    r.file("pkg/first.siv", &permitted);
    fs::write(path, legacy).unwrap();
    let report = r.evaluate();
    assert!(warns(&report), "{report}");
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(report["status"], "DENIED", "{report}");
    assert!(
        report["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["operation"] == "baselines" && v["evidence"]["accepted"]["count"] == 1),
        "{report}"
    );
}

#[test]
fn unchanged_exception_can_cover_new_debt_or_become_stale() {
    let r = extracted_project("exemption-growth");
    r.file(
        "siv/exceptions.siv",
        r#"exceptions p { except existing on app.first for things because "historic debt" }"#,
    );
    r.commit();
    r.rule("first", "!=", "never");
    let v = r.evaluate();
    assert_eq!(v["status"], "DENIED", "{v}");
    assert!(
        v["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|q| q["operation"] == "stale_exceptions" && q["policy"]["decision"] == "DENY"),
        "{v}"
    );
    r.rule("first", "==", "never");
    let v = r.evaluate();
    let growth = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["operation"] == "exceptions")
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(growth["evidence"]["new_exemptions"]["count"], 1, "{v}");
    assert_eq!(growth["change"]["edits"], Value::Null);
}

impl Repo {
    fn extractor(&self) {
        self.file("siv/deps.toml", "[rulesets]\nchecks = { path = '../pkg' }\n\n[extractors]\ntoy = { path = '../extractor' }\n");
        self.file(
            "siv/runtime.toml",
            "[extractors.toy]\ntargets=['app']\ntrusted=true\n",
        );
        self.file("app/main.txt", "app\n");
        self.file("siv/ruleset.siv", "ruleset p { use app.check }\n");
        self.file(
            "pkg/siv.ruleset.toml",
            "[package]\nname='checks'\nversion='0.1.0'\n\n[ruleset]\nrules=['rule.siv']\n",
        );
        self.file(
            "pkg/metamodel.siv",
            "metamodel Demo { entity Item { text: String } }\n",
        );
        self.file("pkg/rule.siv", "rule app.check on Demo { summary \"nonempty item\" docs \"./rule.md\" invariant { for i: Item assert i.text != \"\" } }\n");
        self.file("extractor/siv.extractor.toml", "[package]\nname='toy'\nversion='0.1.0'\n\n[extractor]\ndependencies=[]\nschema='schema.siv'\ncache_scope='per_file'\nfile_patterns=['**/*.txt']\ncommand=['python3','src/extract.py']\n");
        self.file(
            "extractor/schema.siv",
            "metamodel Demo { entity Item { text: String } }\n",
        );
        self.file("extractor/src/extract.py", r#"import json, os, sys
p = json.loads(sys.stdin.read() or "{}")
print(json.dumps({"kind":"header","schema_version":1}))
for target in p.get("targets", []):
    path = target["path"]
    rel = os.path.relpath(path, p["project_root"]).replace(os.sep, "/")
    with open(path) as f: text = f.read().strip()
    print(json.dumps({"kind":"entity","id":"item:" + os.path.basename(path),"type":"Demo.Item","attrs":{"text":text},"source_file":rel,"line":1}))
"#);
        self.fixture("small", "alpha");
    }
    fn fixture(&self, size: &str, text: &str) {
        self.file(
            &format!("extractor/l2/fixtures/{size}/input/a.txt"),
            &format!("{text}\n"),
        );
        self.file(&format!("extractor/l2/fixtures/{size}/expected.facts.jsonl"), &format!("{{\"kind\":\"entity\",\"id\":\"item:a.txt\",\"type\":\"Demo.Item\",\"attrs\":{{\"text\":\"{text}\"}},\"source_file\":\"a.txt\",\"line\":1}}\n"));
    }
}

#[test]
fn editing_a_protected_extractor_fixture_requests_review_but_adding_one_does_not() {
    let edited = Repo::new("edited");
    edited.extractor();
    edited.commit();
    edited.fixture("small", "changed");
    let report = edited.evaluate();
    assert_eq!(report["complete"], true, "{report}");
    assert!(
        report["requests"]
            .as_array()
            .is_some_and(|requests| !requests.is_empty()),
        "{report}"
    );

    let added = Repo::new("added");
    added.extractor();
    added.commit();
    added.fixture("medium", "new fixture");
    let report = added.evaluate();
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(report["requests"], serde_json::json!([]), "{report}");

    let appended = Repo::new("append-input");
    appended.extractor();
    appended.commit();
    appended.file("extractor/l2/fixtures/small/input/b.txt", "beta\n");
    let report = appended.evaluate();
    assert_eq!(report["complete"], true, "{report}");
    assert!(
        report["requests"]
            .as_array()
            .is_some_and(|requests| !requests.is_empty()),
        "{report}"
    );
}

#[test]
fn monorepo_uses_the_same_project_subdirectory_and_ignores_nonsemantic_edits() {
    let r = Repo::new("monorepo");
    r.package();
    let project = "services/órdenes";
    fs::create_dir_all(r.0.join(project)).unwrap();
    fs::rename(r.0.join("siv"), r.0.join(project).join("siv")).unwrap();
    r.file(
        "services/órdenes/siv/deps.toml",
        "[rulesets]\nsecurity={path='../../../pkg'}\n",
    );
    r.commit();
    let rule = fs::read_to_string(r.0.join("pkg/first.siv")).unwrap();
    r.file("pkg/first.siv", &format!("\n\n{rule}\n"));
    let evaluate = || r.cli(&["--project", project, "govern", "--against", "HEAD"], 0);
    let report = evaluate();
    assert_eq!(report["status"], "PASSED", "{report}");
    assert_eq!(report["affected"], json!([]), "{report}");
    r.rule("first", "!=", "other");
    let report = evaluate();
    assert_eq!(report["requests"][0]["rule"], "app.first", "{report}");
}

#[test]
fn moving_an_explicit_file_out_of_a_relative_package_replays_the_fixture() {
    let r = Repo::new("filter-origin");
    r.extractor(); // deps.toml refers to ../extractor
    let manifest = "extractor/siv.extractor.toml";
    let config = fs::read_to_string(r.0.join(manifest)).unwrap();
    r.file(
        manifest,
        &config.replace("'src/extract.py'", "'src/extract.py','build/filter.list'"),
    );
    let script = "extractor/src/extract.py";
    let source = fs::read_to_string(r.0.join(script)).unwrap();
    r.file(
        script,
        &source.replace(
            "    print(json.dumps",
            r#"    # Package files are passed by absolute path. A project-local
    # filter is passed relative to the verifier's work directory.
    if not os.path.isabs(sys.argv[1]):
        with open(sys.argv[1]) as entries:
            if text in entries.read().split(): continue
    print(json.dumps"#,
        ),
    );
    // build/ is outside the ordinary package walk. The argument's spelling,
    // position and bytes stay constant. Only its origin changes.
    r.file("extractor/build/filter.list", "alpha\n");
    r.commit();
    assert_eq!(r.evaluate()["requests"], json!([]));
    fs::remove_file(r.0.join("extractor/build/filter.list")).unwrap();
    r.file("build/filter.list", "alpha\n");
    let report = r.evaluate();
    assert_eq!(report["complete"], true, "{report}");
    let changes = &report["requests"][0]["evidence"]["l2"]["extractors"]["toy"]["small"];
    assert_eq!(changes["count"], 1, "{report}");
    assert_eq!(changes["sample"][0]["kind"], "removed", "{report}");
}

#[test]
fn moving_one_filter_between_arguments_replays_the_protected_fixture() {
    let r = Repo::new("filter-positions");
    r.extractor();
    let manifest = "extractor/siv.extractor.toml";
    let config = fs::read_to_string(r.0.join(manifest)).unwrap();
    r.file(
        manifest,
        &config.replace(
            "'src/extract.py'",
            "'src/extract.py','keep.list','omit.list'",
        ),
    );
    let script = "extractor/src/extract.py";
    let source = fs::read_to_string(r.0.join(script)).unwrap();
    r.file(
        script,
        &source.replace(
            "    print(json.dumps",
            r#"    def listed(name):
        if not os.path.isfile(name): return False
        with open(name) as entries: return text in entries.read().split()
    if listed(sys.argv[2]) and not listed(sys.argv[1]): continue
    print(json.dumps"#,
        ),
    );
    r.file("keep.list", "alpha\n");
    r.commit();
    assert_eq!(r.evaluate()["requests"], json!([]));
    // The application only contains "app". Only the original fixture can
    // demonstrate the behavior change, and both files have identical bytes.
    fs::rename(r.0.join("keep.list"), r.0.join("omit.list")).unwrap();
    let report = r.evaluate();
    assert_eq!(report["complete"], true, "{report}");
    let changes = &report["requests"][0]["evidence"]["l2"]["extractors"]["toy"]["small"];
    assert_eq!(changes["count"], 1, "{report}");
    assert_eq!(changes["sample"][0]["kind"], "removed", "{report}");
}

#[test]
fn fixture_replay_explains_an_attribute_change_without_a_count_change() {
    let r = Repo::new("replay-attribute");
    r.extractor();
    let path = "extractor/src/extract.py";
    let mut source = fs::read_to_string(r.0.join(path)).unwrap();
    source.push_str("assert os.path.isfile('siv/runtime.toml')\n");
    r.file(path, &source);
    r.commit();
    r.file(
        path,
        &source.replace(
            "f.read().strip()",
            "f.read().strip().replace('alpha', 'beta')",
        ),
    );
    let v = r.evaluate();
    assert_eq!(v["complete"], true, "{v}");
    let changes = &v["requests"][0]["evidence"]["l2"]["extractors"]["toy"]["small"];
    assert_eq!(changes["count"], 1, "{v}");
    let record = &changes["sample"][0];
    assert_eq!(record["kind"], "modified", "{v}");
    assert!(record["before"].get("snapshot").is_none());
    assert!(record["after"].get("pair").is_none());
    assert!(record["before"].to_string().contains("alpha"), "{v}");
    assert!(record["after"].to_string().contains("beta"), "{v}");
}

#[test]
fn paired_fixture_evidence_survives_inconclusive_project_execution() {
    for level in ["behavioral", "strict"] {
        let r = Repo::new(&format!("paired-{level}"));
        r.extractor();
        r.file(
            "siv/governance.siv",
            &format!("governance p {{ default {{ protection {level} }} }}"),
        );
        let manifest = "extractor/siv.extractor.toml";
        r.file(
            manifest,
            &fs::read_to_string(r.0.join(manifest)).unwrap().replace(
                "cache_scope='per_file'",
                "cache_scope='per_target'\ntemporal=true",
            ),
        );
        let fixture = "extractor/l2/fixtures/small";
        fs::remove_file(r.0.join(fixture).join("input/a.txt")).unwrap();
        let mut oracle = String::new();
        // Cover full evidence and digest-only fact samples.
        let text = "alpha".repeat(if level == "strict" { 500 } else { 1 });
        for side in ["previous", "current"] {
            r.file(&format!("{fixture}/input/{side}/a.txt"), &text);
            let mut row = json!({"snapshot": side, "fact": {"kind": "entity", "type": "Demo.Item",
                "id": "item", "attrs": {"text": text}, "source_file": "a.txt", "line": 1}});
            if side == "current" {
                row["pair"] = json!({"previous_id": "item", "modified": false});
            }
            oracle.push_str(&format!("{row}\n"));
        }
        r.file(&format!("{fixture}/expected.facts.jsonl"), &oracle);
        let script = "extractor/src/extract.py";
        let source = r#"import json, pathlib, sys
assert pathlib.Path("siv/runtime.toml").is_file() or pathlib.Path("a.txt").is_file()
target, = json.load(sys.stdin)["targets"]
for side, inputs in [("previous", target["previous"]), ("current", target)]:
    file, = inputs["files"]
    row = {"snapshot": side, "fact": {"kind": "entity", "type": "Demo.Item", "id": "item",
        "attrs": {"text": pathlib.Path(file).read_text()}, "source_file": file, "line": 1}}
    if side == "current": row["pair"] = {"previous_id":"item", "modified":False}
    print(json.dumps(row))
"#;
        r.file(script, source);
        assert_eq!(r.cli(&["certify", "extractor"], 0)["certified"], true);
        r.commit();
        r.file(script, &source.replace("False", "True"));
        let report = r.evaluate();
        assert_eq!(report["status"], "INCONCLUSIVE", "{report}");
        assert!(
            report["diagnostics"]
                .to_string()
                .contains("governance cannot replay temporal producers"),
            "{report}"
        );
        let fixture = &report["requests"][0]["evidence"]["l2"]["extractors"]["toy"]["small"];
        assert_eq!(fixture["count"], 1, "{report}");
        let change = &fixture["sample"][0];
        assert_eq!(change["before_digest"].is_string(), level == "strict");
        assert_eq!(change["kind"], "modified");
        assert_eq!(change["before"]["snapshot"], "current");
        assert_eq!(change["after"]["snapshot"], "current");
        assert_eq!(
            change["before"]["pair"],
            json!({"previous_id":"item","modified":false})
        );
        assert_eq!(
            change["after"]["pair"],
            json!({"previous_id":"item","modified":true})
        );
    }
}

#[test]
fn deleting_a_raw_or_transitive_relation_binding_is_reviewed_without_data_loss() {
    for level in ["behavioral", "strict"] {
        let r = Repo::new(level);
        r.package();
        r.file(
            "siv/governance.siv",
            &format!("governance p {{ default {{ protection {level} }} }}"),
        );
        r.file(
            "pkg/metamodel.siv",
            "metamodel M { entity T { name: String } relation T.edge(T) relation T.link(T) }",
        );
        r.file("pkg/first.siv",r#"rule app.first on M { summary "graph" docs "./graph" invariant { for a: T, b: T when a.edge(b) assert false } }"#);
        r.file(
            "siv/ingest/manual.siv",
            "metamodel raw { entity Thing { name: String } relation Thing.calls(Thing) }",
        );
        r.file("siv/binder.siv","binder p { bind things: raw.Thing as M.T bind relation raw.Thing.calls as M.T.link bind relation M.T.link as M.T.edge }");
        r.commit();
        assert_eq!(r.evaluate()["requests"], json!([]));
        r.file(
            "siv/binder.siv",
            "binder p { bind things: raw.Thing as M.T bind relation M.T.link as M.T.edge }",
        );
        let v = r.evaluate();
        // Removing the last supply path prevents candidate evaluation. The
        // governance graph must still explain the edit on each affected rule.
        assert_eq!(v["complete"], false, "{v}");
        assert_eq!(v["status"], "INCONCLUSIVE", "{v}");
        assert!(
            v["diagnostics"].to_string().contains("relation 'M.T.edge'"),
            "{v}"
        );
        // Only app.first reads this edge. Relations never confer T membership.
        let requests = v["requests"].as_array().unwrap();
        assert_eq!(requests.len(), 1, "{v}");
        assert_eq!(requests[0]["rule"], "app.first");
        assert!(
            requests[0]["change"]["binding:relation:raw.Thing.calls->M.T.link"]["before"]
                .is_string(),
            "{v}"
        );
    }
}

#[test]
fn strict_tracks_relation_endpoints_already_present_in_the_rule() {
    let r = Repo::new("endpoint");
    r.package();
    r.file(
        "siv/governance.siv",
        "governance p { default { protection strict } }",
    );
    let model = "metamodel M { entity T { name: String } subset S of T relation T.edge(S) }";
    r.file("pkg/metamodel.siv", model);
    r.file("siv/ingest/manual.siv", model);
    r.file("pkg/first.siv",r#"rule app.first on M { summary "graph" docs "./graph" invariant { for a: T, b: S when a.edge(b) assert false } }"#);
    r.commit();
    r.file("pkg/metamodel.siv", &model.replace("edge(S)", "edge(T)"));
    let v = r.evaluate();
    assert!(
        v["requests"][0]["change"]["relation:M.T.edge"]["before"].is_string(),
        "{v}"
    );
}

#[test]
fn bad_schema_cannot_hide_an_active_extractor() {
    let r = extracted_project("wrong-schema");
    r.file(
        "siv/governance.siv",
        "governance p { default { protection strict } }",
    );
    r.commit();
    r.file(
        "extractor/schema.siv",
        "metamodel raw { entity Other { name: String } }",
    );
    let v = r.cli(&["govern", "evaluate", "--against", "HEAD"], 3);
    assert_eq!(v["status"], "ERROR", "{v}");
    for detail in [
        "binder.siv",
        "unknown entity source 'raw.Thing'",
        "raw.Other",
    ] {
        assert!(v["error"].as_str().unwrap().contains(detail), "{v}");
    }
}

#[test]
fn no_original_fixture_means_the_changed_extractor_needs_review() {
    let r = extracted_project("missing-fixture");
    r.commit();
    r.file(
        "helper.py",
        "def emit(fact): return fact['attrs']['name'] != 'future'\n",
    );
    let v = r.evaluate();
    assert_eq!(v["status"], "PENDING_APPROVAL", "{v}");
    assert_eq!(v["complete"], true, "{v}");
}

#[test]
fn removing_a_rule_does_not_make_another_rules_replay_inconclusive() {
    let r = Repo::new("removed-rule");
    r.package();
    r.commit();
    r.file("siv/ruleset.siv", "ruleset p { use app.first }");
    r.rule("first", "!=", "other");
    let v = r.evaluate();
    assert_eq!(v["complete"], true, "{v}");
    assert_eq!(v["status"], "PENDING_APPROVAL", "{v}");
    assert_eq!(v["requests"].as_array().unwrap().len(), 2, "{v}");
}

#[test]
fn only_the_rule_witnessed_by_the_deleted_scenario_needs_review() {
    let r = Repo::new("scenario-attribution");
    r.package();
    r.commit();
    fs::remove_file(r.0.join("pkg/l2/scenarios/bad.siv")).unwrap();
    let v = r.evaluate();
    assert_eq!(v["complete"], true, "{v}");
    assert_eq!(v["requests"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["requests"][0]["rule"], "app.first", "{v}");
}

#[test]
fn escaped_binder_imports_and_command_scripts_are_inconclusive() {
    let outer = Repo::new("outside");
    let r = extracted_project("inside");
    r.commit();
    outer.file("other.siv", "binder elsewhere {}");
    let other = outer.0.file_name().unwrap().to_str().unwrap();
    r.file(
        "siv/binder.siv",
        &format!("binder p {{ import \"../../{other}/other.siv\" }}"),
    );
    let v = r.evaluate();
    assert_eq!(v["complete"], false, "{v}");
    assert!(v["diagnostics"].to_string().contains("snapshot"), "{v}");
    r.git(&["restore", "siv/binder.siv"]);
    outer.file(
        "external.py",
        "from pathlib import Path\nPath('was-called').touch()\n",
    );
    let manifest = "extractor/siv.extractor.toml";
    let command = fs::read_to_string(r.0.join(manifest)).unwrap();
    for script in [
        outer.0.join("external.py").display().to_string(),
        format!("../../{other}/external.py"),
    ] {
        r.file(manifest, &command.replace("extract.py", &script));
        let v = r.evaluate();
        assert_eq!(v["complete"], false, "{v}");
        assert!(v["diagnostics"].to_string().contains("snapshot"), "{v}");
        assert!(!r.0.join("was-called").exists());
    }
}

#[cfg(unix)]
#[test]
fn verifier_path_hashes_the_invoked_binary_and_replays_the_original_fixtures() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new("path-env");
    r.extractor();
    let manifest = "extractor/siv.extractor.toml";
    let command = fs::read_to_string(r.0.join(manifest)).unwrap();
    r.file(
        manifest,
        &command.replace("'python3','src/extract.py'", "'project-tool'"),
    );
    r.file(
        "siv/governance.siv",
        "governance p { default { protection strict } }",
    );
    r.commit();
    let tools = Repo::new("bin-paths");
    let program = format!(
        "#!/usr/bin/env python3\n{}",
        fs::read_to_string(r.0.join("extractor/src/extract.py")).unwrap()
    );
    let install = |name: &str, code: &str| {
        let target = format!("{name}/project-tool");
        tools.file(&target, code);
        fs::set_permissions(tools.0.join(&target), fs::Permissions::from_mode(0o755)).unwrap();
        format!(
            "{}:{}",
            tools.0.join(name).display(),
            std::env::var("PATH").unwrap()
        )
    };
    let reference = install("a", &program);
    let proposed = install("b", &program);
    let check = || {
        r.cli(
            &[
                "govern",
                "--against",
                "HEAD",
                "--reference-path",
                &reference,
                "--proposed-path",
                &proposed,
            ],
            0,
        )
    };
    let v = check();
    assert_eq!(v["status"], "PASSED", "{v}");
    install(
        "b",
        &program.replace(
            "f.read().strip()",
            "f.read().strip().replace('alpha','beta')",
        ),
    );
    let v = check();
    assert_eq!(v["status"], "PENDING_APPROVAL", "{v}");
    assert_eq!(
        v["requests"][0]["evidence"]["l2"]["extractors"]["toy"]["small"]["count"], 1,
        "{v}"
    );
}

#[test]
fn authorization_persists_validation_errors_without_calling_the_provider() {
    let r = Repo::new("invalid-report");
    let mut report = r.evaluate();
    report["requests"][0]["fingerprint"] = json!("invalid");
    r.file("report.json", &report.to_string());
    let v = r.cli(
        &[
            "govern",
            "authorize",
            "report.json",
            "--report",
            "result.json",
        ],
        3,
    );
    assert_eq!(v["status"], "ERROR");
    let saved: Value = serde_json::from_slice(&fs::read(r.0.join("result.json")).unwrap()).unwrap();
    assert_eq!(saved, v);
}

#[test]
fn removing_one_of_two_opaque_backends_is_reviewable() {
    let r = extracted_project("opaque-backend-removed");
    r.file(
        "pkg/second.siv",
        r#"opaque rule app.second on M { summary "second" reason "external" docs "d" }"#,
    );
    for id in ["native", "other"] {
        r.file(
            &format!("pkg/backends/{id}/backend.toml"),
            &format!(
                r#"id = "{id}"
rule = "app.second"
kind = "formal"
regime = "exact_static"
command = ["sh", "check.sh"]
timeout_ms = 3000
"#
            ),
        );
        r.file(
            &format!("pkg/backends/{id}/check.sh"),
            r#"cat >/dev/null
printf '%s\n' '{"kind":"done","status":"pass"}'
"#,
        );
    }
    r.commit();
    let control = r.evaluate();
    assert_eq!(control["status"], "PASSED", "{control}");
    r.file(
        "siv/exceptions.siv",
        r#"exceptions p { except present on app.first for things because "legacy" }"#,
    );
    let exempt = r.evaluate();
    assert_eq!(exempt["requests"].as_array().unwrap().len(), 1, "{exempt}");
    assert_eq!(exempt["requests"][0]["backend"], "declarative", "{exempt}");
    r.file("siv/exceptions.siv", "exceptions p {}");
    fs::remove_dir_all(r.0.join("pkg/backends/native")).unwrap();
    let v = r.evaluate();
    assert_eq!(v["status"], "PENDING_APPROVAL", "{v}");
    assert_eq!(v["complete"], true, "{v}");
    assert!(
        v["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|q| q["backend"] == "native" && q["operation"] == "verifier_weakening"),
        "{v}"
    );
}

#[test]
fn strict_tracks_entity_bindings_and_rejects_untyped_relation_endpoints() {
    for (receiver, param) in [("Link", "Tagged"), ("Tagged", "Link")] {
        let r = extracted_project("typed-endpoints");
        r.file(
            "siv/governance.siv",
            "governance p { default { protection strict } }",
        );
        r.file(
            "pkg/metamodel.siv",
            &format!(
                "metamodel M {{
            entity T {{ name: String }}
            entity Link {{ name: String }}
            entity Policy {{ name: String }}
            subset Tagged of Policy
            relation {receiver}.protects({param})
        }}"
            ),
        );
        r.file(
            "pkg/first.siv",
            r#"rule app.first on M {
            summary "matching policy" docs "./rule.md"
            invariant { for t: T assert exists p: Policy where p.name == t.name }
        }"#,
        );
        r.file(
            "extractor/schema.siv",
            "metamodel raw { entity Thing { name: String } entity Policy { name: String } }",
        );
        r.file("data/rows.jsonl", r#"{"kind":"entity","type":"raw.Thing","id":"t","attrs":{"name":"orders"},"source_file":"data/rows.jsonl","line":1}
{"kind":"entity","type":"raw.Policy","id":"p","attrs":{"name":"orders"},"source_file":"data/rows.jsonl","line":2}
"#);
        let base = "bind things: raw.Thing as M.T bind policies: raw.Policy as M.Policy";
        r.file("siv/binder.siv", &format!("binder p {{ {base} }}"));
        r.commit();
        r.cli(&["run"], 0);

        // Neither position on the relation grants membership in Policy.
        r.file("siv/extractors/shadow/siv.extractor.toml", "[package]\nname='shadow'\nversion='1.0.0'\n[extractor]\ndependencies=[]\ncache_scope='per_target'\nfile_patterns=['**/*.jsonl']\ncommand=['python3','extract.py']\n");
        r.file(
            "siv/extractors/shadow/schema.siv",
            "metamodel dummy { entity Node { name: String } relation Node.edge(Node) }",
        );
        let script = r#"print('{"kind":"entity","type":"dummy.Node","id":"shadow","attrs":{"name":"orders"},"source_file":"data/rows.jsonl","line":1}')
print('{"kind":"relation","name":"dummy.Node.edge","from":"shadow","to":["shadow"],"source_file":"data/rows.jsonl","line":1}')
"#;
        r.file("siv/extractors/shadow/extract.py", script);
        r.file(
            "siv/runtime.toml",
            "[extractors.facts]\ntargets=['data']\n[extractors.shadow]\ntargets=['data']\n",
        );
        let relation = format!("M.{receiver}.protects");
        r.file(
            "siv/binder.siv",
            &format!("binder p {{ {base} bind relation dummy.Node.edge as {relation} }}"),
        );
        let bad = r.cli(&["run", "--govern", "--against", "HEAD"], 3);
        assert_eq!(bad["validation"]["status"], "aborted", "{bad}");
        assert_eq!(bad["validation"]["phase"], "binding", "{bad}");
        assert!(bad["validation"].get("verdicts").is_none());

        r.file(
            "siv/binder.siv",
            &format!("binder p {{ {base} bind nodes: dummy.Node as M.Link, M.Tagged bind relation dummy.Node.edge as {relation} }}"),
        );
        let check = |v: &Value| {
            assert_eq!(v["status"], "PENDING_APPROVAL", "{v}");
            // app.second reads T only and must remain unaffected.
            assert_eq!(v["requests"].as_array().unwrap().len(), 1, "{v}");
            assert_eq!(v["requests"][0]["rule"], "app.first", "{v}");
            assert!(
                v["requests"][0]["change"]["extractor:shadow"]["after"].is_string(),
                "{v}"
            );
        };
        let v = r.evaluate();
        check(&v);
        let key = format!("binding:relation:dummy.Node.edge->{relation}");
        // app.first reads Policy members but never navigates the relation.
        assert!(v["requests"][0]["change"].get(key).is_none(), "{v}");
        r.commit();
        r.file(
            "siv/extractors/shadow/extract.py",
            &script.replace("orders", "invoices"),
        );
        check(&r.evaluate());
    }
}

#[test]
fn candidate_violation_takes_precedence_over_incomplete_comparison() {
    let r = extracted_project("mixed-exit");
    // The reference cannot run. The repaired candidate produces a real violation.
    r.file("helper.py", "raise RuntimeError('reference unavailable')\n");
    r.commit();
    r.file("helper.py", "def emit(fact): return True\n");
    let run = r.cli(&["run", "--govern", "--against", "HEAD"], 1);
    assert_eq!(run["status"], "INCONCLUSIVE", "{run}");
    assert_eq!(run["validation"]["status"], "completed");
    assert_eq!(run["validation"]["exit_code"], 1);
    assert_eq!(run["exit_code"], 1);
}

#[test]
fn governed_candidate_abort_preserves_the_real_extraction_error() {
    let r = extracted_project("candidate-crash");
    r.commit();
    r.file("helper.py", "raise RuntimeError('candidate failed')\n");
    let plain = r.cli(&["run"], 3);
    let run = r.cli(&["run", "--govern", "--against", "HEAD"], 3);
    assert_eq!(run["schema_version"], 1);
    assert_eq!(run["validation_exit_code"], Value::Null);
    assert_eq!(run["exit_code"], 3);
    let candidate = &run["validation"];
    assert_eq!(candidate["status"], "aborted");
    assert_eq!(candidate["schema_version"], 3);
    assert_eq!(candidate["phase"], "extraction");
    assert_eq!(candidate["diagnostics"][0]["extractor"], "facts");
    assert!(candidate.get("verdicts").is_none());
    for key in ["exit_code", "phase", "status", "schema_version"] {
        assert_eq!(candidate[key], plain[key]);
    }
}

#[cfg(unix)]
#[test]
fn candidate_abort_keeps_saved_authorization_inconclusive() {
    let r = extracted_project("saved-abort");
    let (mut cmd, base, head, merge) = merge_evaluation(&r, |r| {
        // Change only application input so no verifier change needs approval.
        r.file("data/rows.jsonl", "invalid JSON\n");
    });
    let out = cmd.args(["--report", "evaluation.json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let saved: Value =
        serde_json::from_slice(&fs::read(r.0.join("evaluation.json")).unwrap()).unwrap();
    assert_eq!(saved["complete"], false);
    assert_eq!(saved.get("validation_exit_code"), Some(&Value::Null));
    let authorize = mock_authorizer(&r, base, head, merge);
    assert_eq!(authorize(2)["status"], "INCONCLUSIVE");
    let audit = checked(
        r.command()
            .args([
                "govern",
                "authorize",
                "evaluation.json",
                "--repository",
                "org/name",
                "--pr",
                "42",
                "--mode",
                "audit",
                "--format",
                "json",
            ])
            .env("PATH", &r.0)
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(audit["status"], "INCONCLUSIVE");
}

#[test]
fn migrating_an_unresolvable_base_producer_is_inconclusive() {
    let r = Repo::new("producer_base");
    r.package();
    r.file("siv/binder.siv", "binder b { bind raw.Row as M.T }");
    r.commit();
    r.file(
        "siv/ingest/raw.siv",
        "metamodel raw { entity Row { name: String } }",
    );
    let report = r.evaluate();
    assert_eq!(report["complete"], false, "{report}");
    assert_eq!(report["status"], "INCONCLUSIVE", "{report}");
    assert!(
        report["diagnostics"]
            .to_string()
            .contains("base producer contract unavailable"),
        "{report}"
    );
}

#[test]
fn unclassified_gate_follows_the_producer_across_pins_and_qualification() {
    let r = Repo::new("gate-source");
    for id in ["api", "other"] {
        r.file(
            &format!("siv/ingest/{id}.siv"),
            "metamodel raw { entity Node {} }",
        );
    }
    r.file(
        "siv/binder.siv",
        "binder p { unclassified raw.Node => fail }",
    );
    r.file("siv/runtime.toml", "[binding_sources]\n'raw.Node'='api'\n");
    r.commit();
    r.file(
        "siv/runtime.toml",
        "[binding_sources]\n'raw.Node'='other'\n",
    );
    let v = r.evaluate();
    assert_eq!(v["status"], "PENDING_APPROVAL", "{v}");
    let request = &v["requests"][0];
    assert_eq!(request["operation"], "project_settings", "{v}");
    let change = &request["change"]["unclassified:raw.Node"];
    assert_eq!(change["source"]["extractor_id"], "api");
    assert_eq!(change["candidate_selector_source"]["extractor_id"], "other");
    assert!(change["after"].is_null());
    r.file("siv/runtime.toml", "");
    r.file(
        "siv/binder.siv",
        "binder p { unclassified api.raw.Node => fail }",
    );
    assert_eq!(r.evaluate()["requests"], json!([]));
    r.file(
        "siv/binder.siv",
        "binder p { unclassified api.raw.Node => warn }",
    );
    assert_eq!(r.evaluate()["requests"][0]["operation"], "project_settings");
}

#[test]
fn identical_invalid_graphs_do_not_supply_governance_evidence() {
    let r = extracted_project("invalid-both");
    r.file(
        "extractor/schema.siv",
        "metamodel raw { entity Thing { name: String } relation Thing.link(Thing) }",
    );
    r.file(
        "pkg/metamodel.siv",
        "metamodel M { entity T { name: String } relation T.link(T) }",
    );
    r.file(
        "siv/binder.siv",
        "binder p { bind things: raw.Thing as M.T bind relation raw.Thing.link as M.T.link }",
    );
    r.cli(&["baseline", "freeze"], 0);
    let path = r.0.join("siv/baselines/app.first.json");
    let frozen = fs::read(&path).unwrap();
    let mut rows = fs::read_to_string(r.0.join("data/rows.jsonl")).unwrap();
    rows.push_str(r#"{"kind":"relation","name":"raw.Thing.link","from":"x","to":["absent"],"source_file":"data/rows.jsonl","line":3}"#);
    r.file("data/rows.jsonl", &rows);
    r.commit();
    for report in [
        r.evaluate(),
        r.cli(&["run", "--govern", "--against", "HEAD"], 3),
    ] {
        assert_eq!(report["complete"], false, "{report}");
        assert_eq!(report["status"], "INCONCLUSIVE");
        assert_eq!(report["validation_exit_code"], Value::Null);
        let diagnostics = report["diagnostics"].as_array().unwrap();
        for side in ["reference execution", "candidate execution"] {
            assert!(
                diagnostics
                    .iter()
                    .any(|d| d.as_str().is_some_and(|msg| msg.contains(side)
                        && msg.contains("absent")
                        && msg.contains("raw.Thing.link"))),
                "{report}"
            );
        }
        assert!(report["requests"].as_array().unwrap().is_empty());
        if let Some(validation) = report.get("validation") {
            assert_eq!(validation["phase"], "binding");
            assert!(validation.get("verdicts").is_none());
        }
    }
    for command in ["freeze", "prune"] {
        r.cli(&["baseline", command], 3);
        assert_eq!(fs::read(&path).unwrap(), frozen);
    }
    // Both verifiers run on the repaired system. The original violation is still present.
    facts(&r, "x");
    let recovered = r.cli(&["run", "--govern", "--against", "HEAD"], 0);
    assert_eq!(recovered["complete"], true, "{recovered}");
    assert_eq!(recovered["validation"]["baselined_findings"], 1);
    assert_eq!(fs::read(&path).unwrap(), frozen);
}

#[test]
fn missing_governance_dependency_identifies_snapshot_alias_and_configured_path() {
    for side in ["base", "candidate"] {
        let r = Repo::new(side);
        r.package();
        let bad = "[rulesets]\nsecurity = {path='../missing-pkg'}\n";
        if side == "base" {
            r.file("siv/deps.toml", bad);
        }
        r.commit();
        if side == "base" {
            r.package();
        } else {
            r.file("siv/deps.toml", bad);
        }
        let v = r.evaluate();
        assert_eq!(v["complete"], false, "{v}");
        let msg = v["diagnostics"].to_string();
        for key in [side, "security", "../missing-pkg", "cannot be resolved"] {
            assert!(msg.contains(key), "{msg}");
        }
    }
}

#[test]
fn report_a_rule_edit_without_observed_loss_and_keep_the_approval_decision() {
    let r = extracted_project("no-observed-loss");
    let path = r.0.join("pkg/first.siv");
    let candidate = fs::read_to_string(&path).unwrap();
    // Dropping the second obligation weakens the rule on a future input.
    // Neither the current code nor the replay suite contains "retired".
    let base = candidate.replace(
        "t.name != \"bad\"",
        "t.name != \"bad\" and t.name != \"retired\"",
    );
    r.file("pkg/first.siv", &base);
    r.commit();
    r.file("pkg/first.siv", &candidate);
    let v = r.evaluate();
    assert_eq!(v["complete"], true, "{v}");
    assert_eq!(v["requests"], json!([]), "{v}");
    assert!(
        v["affected"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["rule"] == "app.first" && e["rule_edit_without_observed_loss"] == true),
        "{v}"
    );
    let out = r
        .command()
        .args(["govern", "evaluate", "--against", "HEAD"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("no observed coverage or violation loss")
    );
}

#[test]
fn shared_scenario_witness_is_protected_and_only_the_failing_rule_gets_credit() {
    let r = Repo::new("shared-scenario");
    r.package();
    fs::remove_file(r.0.join("pkg/l2/scenarios/bad.siv")).unwrap();
    let path = "pkg/l2/scenarios/mixed.siv";
    r.file(path, r#"scenario mixed on M expect { app.first: fail, app.second: pass } { T t { name: "bad" } }"#);
    r.commit();
    r.rule("first", "!=", "changed");
    let v = r.evaluate();
    let cases = &v["requests"][0]["evidence"]["l2"]["scenarios"];
    assert_eq!(cases["negative_evidence"], true, "{v}");
    assert_eq!(cases["losses"].as_object().unwrap().len(), 1, "{v}");
    r.rule("first", "!=", "bad");
    fs::remove_file(r.0.join(path)).unwrap();
    let v = r.evaluate();
    assert_eq!(v["requests"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["requests"][0]["rule"], "app.first", "{v}");
}

#[test]
fn scenario_cli_identifies_unlisted_failures_even_when_the_package_verdict_matches() {
    if std::env::var("SIV_SKIP_Z3").as_deref() == Ok("1") {
        return;
    }
    let r = Repo::new("shared-cli");
    r.package();
    r.file(
        "pkg/l2/scenarios/both.siv",
        r#"scenario both on M expect { app.first: fail } {
        T a { name: "bad" }
        T b { name: "forbidden" }
    }"#,
    );
    let json = r.cli(&["certify", "pkg"], 1);
    assert_eq!(json["certified"], false);
    let sc = json["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "both")
        .unwrap();
    assert_eq!(sc["expected_rules"], json!({"app.first":"FAIL"}));
    assert_eq!(sc["expected"], sc["actual"]);
    assert_eq!(sc["passed"], false);
    let output = r.command().args(["certify", "pkg"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("app.second / declarative:app.second reported an undeclared FAIL"),
        "{text}"
    );
}

#[test]
fn governance_can_replay_an_old_suite_during_a_helper_move() {
    let r = Repo::new("old-helper");
    r.package();
    let path = "pkg/l2/scenarios/bad.siv";
    let helper = r#"predicate helper(t: T) = t.name != "unused""#;
    let case = fs::read_to_string(r.0.join(path)).unwrap();
    r.file(path, &format!("{helper}\n{case}"));
    r.commit();
    let err = r.cli(&["test", "pkg"], 3);
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("only scenario declarations")
    );

    r.file(path, &case);
    let rule = fs::read_to_string(r.0.join("pkg/first.siv")).unwrap();
    r.file("pkg/first.siv", &format!("{rule}\n{helper}"));
    let moved = r.evaluate();
    assert_eq!(moved["complete"], true, "{moved}");

    // Moving the helper cannot erase the old failing example.
    r.file(
        "pkg/first.siv",
        &format!("{}\n{helper}", rule.replace("\"bad\"", "\"other\"")),
    );
    let changed = r.evaluate();
    assert_eq!(changed["complete"], true, "{changed}");
    let request = changed["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["rule"] == "app.first")
        .unwrap();
    let evidence = &request["evidence"]["l2"]["scenarios"];
    assert_eq!(evidence["negative_evidence"], true, "{changed}");
    assert_eq!(
        evidence["losses"].as_object().unwrap().len(),
        1,
        "{changed}"
    );
}

#[test]
fn migrated_legacy_witness_still_protects_the_original_failing_rule() {
    let r = Repo::new("legacy-witness");
    r.package();
    let current = "pkg/l2/scenarios/bad.siv";
    let legacy = "pkg/l2/negative/bad.siv";
    fs::remove_file(r.0.join(current)).unwrap();
    r.file(
        legacy,
        r#"scenario bad on M expect fail { T t { name: "bad" } }"#,
    );
    r.file(
        "pkg/l2/mutants/mutant.siv",
        r#"scenario mutant on M expect fail { T x { name: "bad" } }"#,
    );
    r.file(
        "pkg/l2/positive/good.siv",
        r#"scenario good on M expect pass { T t { name: "ok" } }"#,
    );
    r.commit();

    // Replay the protected inputs, even when the candidate has removed the witnesses.
    r.rule("first", "!=", "other");
    fs::remove_dir_all(r.0.join("pkg/l2")).unwrap();
    r.file(
        current,
        r#"scenario bad on M expect { app.first: fail } { T t { name: "other" } }"#,
    );
    let v = r.evaluate();
    assert_eq!(v["complete"], true, "{v}");
    let item = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["rule"] == "app.first")
        .unwrap();
    let cases = &item["evidence"]["l2"]["scenarios"];
    assert_eq!(cases["negative_evidence"], true, "{v}");
    assert_eq!(cases["losses"]["negative/bad"]["count"], 1, "{v}");
    assert_eq!(cases["losses"]["mutants/mutant"]["count"], 1, "{v}");

    // Restore the other protected paths and move just the original negative.
    r.git(&["restore", "pkg"]);
    fs::remove_file(r.0.join(legacy)).unwrap();
    r.file(
        current,
        r#"scenario bad on M expect { app.first: fail } { T t { name: "bad" } }"#,
    );
    let v = r.evaluate();
    assert_eq!(v["complete"], true, "{v}");
    assert_eq!(v["requests"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["requests"][0]["rule"], "app.first", "{v}");
}

#[test]
fn comparison_help_distinguishes_temporal_targets_from_protected_revisions() {
    let help = |cmd: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_siv"))
            .args(cmd)
            .arg("--help")
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    for path in [&["govern"][..], &["govern", "evaluate"][..]] {
        let text = help(path);
        assert!(text.contains("Exact protected revision"), "{text}");
        assert!(
            text.contains("merge base with the default branch"),
            "{text}"
        );
        assert!(!text.contains("Temporal run target"), "{text}");
    }
    let run = help(&["run"]);
    assert!(run.contains("Temporal run target (merge base)"), "{run}");
    assert!(
        run.contains("exact protected revision with --govern"),
        "{run}"
    );
}

#[cfg(unix)]
#[test]
fn a_protected_exception_link_must_stay_inside_its_own_snapshot() {
    let r = Repo::new("exception-link");
    r.package();
    let file = r.0.join("siv/exceptions.siv");
    fs::rename(&file, r.0.join("old.siv")).unwrap();
    std::os::unix::fs::symlink(r.0.join("old.siv"), &file).unwrap();
    r.commit();
    fs::remove_file(&file).unwrap();
    fs::copy(r.0.join("old.siv"), &file).unwrap();
    let report = r.evaluate();
    assert_eq!(report["complete"], false, "{report}");
    let diagnostic = report["diagnostics"].to_string();
    assert!(
        diagnostic.contains("base") && diagnostic.contains("outside the Git snapshot"),
        "{report}"
    );
}

#[cfg(unix)]
#[test]
fn solver_wrapper_edits_require_review_even_with_unchanged_configuration() {
    use std::os::unix::fs::PermissionsExt;
    for level in ["behavioral", "strict"] {
        let r = Repo::new(&format!("solver-{level}"));
        r.package();
        r.file(
            "siv/governance.siv",
            &format!("governance p {{ default {{ protection {level} }} }}"),
        );
        r.file("siv/runtime.toml", "[solver]\nbinary='./tools/solver'\n");
        let file = "tools/solver";
        r.file(file, "#!/bin/sh\nexec z3 \"$@\"\n");
        fs::set_permissions(r.0.join(file), fs::Permissions::from_mode(0o755)).unwrap();
        r.commit();
        assert_eq!(r.evaluate()["status"], "PASSED");

        r.file(file, "#!/bin/sh\nexec z3 -T:15 \"$@\"\n");
        let report = r.cli(&["run", "--govern", "--against", "HEAD"], 1);
        assert_eq!(report["status"], "PENDING_APPROVAL", "{report}");
        assert_eq!(report["validation_exit_code"], 0);
        let request = &report["requests"][0];
        assert_eq!(request["operation"], "project_settings");
        let hashes = &request["change"]["solver_executable"];
        assert!(hashes[0].is_string() && hashes[1].is_string());
        assert_ne!(hashes[0], hashes[1]);
        assert_eq!(request["id"], r.evaluate()["requests"][0]["id"]);
        r.file(file, "#!/bin/sh\nexec z3 -T:20 \"$@\"\n");
        assert_ne!(request["id"], r.evaluate()["requests"][0]["id"]);
    }
}

#[cfg(unix)]
#[test]
fn unavailable_project_solver_identifies_the_affected_checkout() {
    let r = Repo::new("missing-solver");
    r.package();
    r.file("siv/runtime.toml", "[solver]\nbinary='./tools/solver'\n");
    r.commit();
    for side in ["base", "candidate"] {
        let report = r.evaluate();
        assert_eq!(report["status"], "INCONCLUSIVE", "{report}");
        let message = report["diagnostics"][0].as_str().unwrap();
        assert!(
            message.contains(side) && message.contains("./tools/solver"),
            "{message}"
        );
        if side == "base" {
            r.file("tools/solver", "#!/bin/sh\nexec z3 \"$@\"\n");
            r.commit();
            fs::remove_file(r.0.join("tools/solver")).unwrap();
        }
    }
}
