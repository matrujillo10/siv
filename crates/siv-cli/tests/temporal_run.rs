//! Real Git repositories, candidate policy, producer subprocesses and SQLite.
//! The miniature uses one source row per function and an explicit predecessor ID.
use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

const RUNTIME: &str = "[temporal]\nagainst='main'\n[extractors.audit]\ntargets=['src']\n";
const RULES: &str = r#"
temporal rule code.ratchet on Code {
  summary "No regression"
  docs "ratchet.md"
  invariant { for f: Function when exists(previous.f) assert f.complexity <= 10 or f.complexity <= previous.f.complexity }
}
temporal rule code.preserve on Code {
  summary "Keep the API"
  docs "api.md"
  invariant { for f: previous.Function assert not deleted(f) }
}
rule code.limit on Code {
  allow baseline
  summary "Regular candidate rule"
  docs "limit.md"
  invariant { for f: Function assert f.complexity <= 15 }
}
"#;
const EXTRACT: &str = r#"
import json,pathlib,sys
target,=json.load(sys.stdin)["targets"]
seen={}
for snapshot,side in [("previous",target["previous"]),("current",target)]:
 for path in side["files"]:
  for line,row in enumerate(pathlib.Path(path).read_text().splitlines(),1):
   name,value,*old=row.split()
   result={"snapshot":snapshot,"fact":{"kind":"entity","type":"raw.Function","id":name,
           "attrs":{"complexity":int(value)},"source_file":path,"line":line}}
   if snapshot=="previous": seen[name]=value
   elif old: result["pair"]={"previous_id":old[0],"modified":seen.get(old[0])!=value}
   print(json.dumps(result))
"#;

struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Repo {
    fn new(label: &str) -> Self {
        let r = Self(std::env::temp_dir().join(format!("siv-t01-{label}-{}", std::process::id())));
        fs::create_dir(&r.0).unwrap();
        r.git(&["init", "-q", "-b", "main"]);
        r.write(
            "siv/deps.toml",
            "[rulesets]\nchecks={path='../checks'}\n[extractors]\naudit={path='../audit'}\n",
        );
        r.write("siv/runtime.toml", RUNTIME);
        r.write(
            "siv/binder.siv",
            "binder app { bind raw.Function as Code.Function }",
        );
        r.write(
            "siv/ruleset.siv",
            "ruleset app { use code.ratchet use code.preserve use code.limit }",
        );
        r.write("checks/siv.ruleset.toml","[package]\nname='checks'\nversion='1.0.0'\n[ruleset]\nmetamodel='model.siv'\nrules=['rules.siv']\n");
        r.write(
            "checks/model.siv",
            "metamodel Code {entity Function {complexity: Int}}",
        );
        r.write("checks/rules.siv", RULES);
        r.write("audit/siv.extractor.toml","[package]\nname='audit'\nversion='1.0.0'\n[extractor]\ntemporal=true\ndependencies=[]\ncache_scope='per_target'\ncommand=['python3','-I','-B','extract.py']\nfile_patterns=['*.fn']\n");
        r.write(
            "audit/schema.siv",
            "metamodel raw {entity Function {complexity: Int}}",
        );
        r.write("audit/extract.py", EXTRACT);
        r.write("src/app.fn", "original 15 original\n");
        r.git(&["add", "."]);
        r.git(&["commit", "-qm", "reference"]);
        r.git(&["switch", "-qc", "topic"]);
        r
    }
    fn write(&self, path: &str, body: &str) {
        let p = self.0.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap()
    }
    fn cmd(&self, binary: &str, args: &[&str]) -> Output {
        self.local(Command::new(binary).args(args))
    }
    fn local(&self, cmd: &mut Command) -> Output {
        self.execute(cmd, &self.0)
    }
    fn outside(&self, args: &[&str]) -> Output {
        self.execute(
            Command::new(env!("CARGO_BIN_EXE_siv"))
                .arg("--project")
                .arg(&self.0)
                .args(args),
            self.0.parent().unwrap(),
        )
    }
    fn execute(&self, cmd: &mut Command, cwd: &std::path::Path) -> Output {
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(key);
            }
        }
        // Each fixture is a local repository. An outer CI pull request has
        // unrelated parent SHAs and must never select the PR governance path.
        cmd.current_dir(cwd)
            .env_remove("GITHUB_EVENT_NAME")
            .env_remove("GITHUB_EVENT_PATH")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .output()
            .unwrap()
    }
    fn git(&self, args: &[&str]) -> String {
        let out = self.cmd(
            "git",
            &[
                &[
                    "-c",
                    "user.name=SIV",
                    "-c",
                    "user.email=ci@example.org",
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ][..],
                args,
            ]
            .concat(),
        );
        assert!(out.status.success(), "{args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    fn run(&self, args: &[&str], code: i32) -> Value {
        let out = self.cmd(
            env!("CARGO_BIN_EXE_siv"),
            &[&["--format", "json", "run"][..], args].concat(),
        );
        assert_eq!(out.status.code(), Some(code), "{args:?} {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
}
fn verdict<'a>(report: &'a Value, rule: &str) -> &'a Value {
    report["verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["rule"] == rule)
        .unwrap()
}

#[test]
fn staged_index_pins_all_verifier_inputs_and_uses_the_same_pr_base_as_local() {
    let r = Repo::new("staged");
    let reference = r.git(&["rev-parse", "main"]);
    r.write("src/app.fn", "original 12 original\n");
    r.git(&["commit", "-qam", "first improvement"]);
    // The target advances independently. Both explicit and configured forms
    // compare to the common ancestor, preserving the PR's net improvement.
    r.git(&["switch", "-q", "main"]);
    r.write("src/app.fn", "original 11 original\n");
    r.git(&["commit", "-qam", "upstream improvement"]);
    r.git(&["switch", "-q", "topic"]);
    r.write("src/app.fn", "renamed 14 original\n");
    r.git(&["add", "src/app.fn"]);
    let tree = r.git(&["write-tree"]);
    r.write("src/app.fn", "renamed 16 original\n");
    let local = r.run(&["--profile"], 1);
    let before = fs::read(r.0.join(".siv/cache/facts.db")).unwrap();
    assert_eq!(local["snapshots"]["base_commit"], reference);
    assert_eq!(verdict(&local, "code.ratchet")["status"], "FAIL");
    assert_eq!(verdict(&local, "code.limit")["status"], "FAIL");
    assert_eq!(verdict(&local, "code.preserve")["status"], "PASS");
    // Neither the candidate inputs nor its policy, settings or extractor can
    // leak from the working tree.
    for path in [
        "siv/runtime.toml",
        "siv/ruleset.siv",
        "siv/binder.siv",
        "siv/exceptions.siv",
        "siv/baselines/code.limit.json",
        "checks/rules.siv",
        "audit/extract.py",
        "audit/schema.siv",
    ] {
        r.write(path, "broken");
    }
    for args in [
        &["--staged"][..],
        &["--staged", "--against", "main"],
        &["--staged", "--against", &reference],
    ] {
        let report = r.run(args, 0);
        assert_eq!(report["snapshots"]["staged_tree"], tree);
        assert_eq!(report["snapshots"]["base_commit"], reference);
        assert_eq!(
            report["snapshots"]["previous_targets"]["audit"][0]["matched_files"],
            1
        );
        assert_eq!(report["total_invariants"], 3);
    }
    let head = r.run(&["--staged", "--against", "HEAD"], 1);
    assert_eq!(verdict(&head, "code.ratchet")["status"], "FAIL");
    assert_eq!(verdict(&head, "code.limit")["status"], "PASS");
    assert_eq!(tree, r.git(&["write-tree"]));
    assert_eq!(before, fs::read(r.0.join(".siv/cache/facts.db")).unwrap());
}

#[test]
fn missing_context_and_malformed_pair_abort_without_verdict() {
    let r = Repo::new("missing");
    r.write("siv/runtime.toml", "[extractors.audit]\ntargets=['src']\n");
    for args in [&[][..], &["--against", "unknown-ref"]] {
        let report = r.run(args, 3);
        assert_eq!(report["phase"], "snapshot");
        assert!(report.get("verdicts").is_none());
    }
    r.run(&["--against", "HEAD", "--no-cache"], 0);
    r.write("src/app.fn", "renamed 11 missing\n");
    let err = r.run(&["--against", "HEAD", "--no-cache"], 3);
    assert_eq!(err["phase"], "extraction");
    assert!(err["message"].as_str().unwrap().contains("missing"));
    assert!(!r.0.join(".siv/cache/facts.db").exists());
}

#[test]
fn previous_only_rule_retains_its_producer_and_binding_in_the_impact_graph() {
    let r = Repo::new("historical-impact");
    r.write(
        "siv/governance.siv",
        "governance p { default { protection strict } }",
    );
    r.write("siv/ruleset.siv", "ruleset app { use code.preserve }");
    r.write(
        "checks/rules.siv",
        &RULES.replace(
            "assert not deleted(f)",
            "assert previous.f.complexity <= 20",
        ),
    );
    r.git(&["add", "."]);
    r.git(&["commit", "-qm", "Protect historical reads"]);
    r.write(
        "audit/extract.py",
        &format!("{EXTRACT}\n# changed producer\n"),
    );
    r.write(
        "siv/binder.siv",
        "binder app { bind raw.Function where complexity >= 0 as Code.Function }",
    );
    // The input graph is built independently of the application verdict.
    let out = r.cmd(
        env!("CARGO_BIN_EXE_siv"),
        &[
            "--format",
            "json",
            "govern",
            "evaluate",
            "--against",
            "HEAD",
        ],
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let request = report["requests"]
        .as_array()
        .unwrap_or_else(|| panic!("{report}"))
        .iter()
        .find(|q| q["rule"] == "code.preserve")
        .unwrap_or_else(|| panic!("{report}"));
    let changes = request["change"].as_object().unwrap();
    assert!(changes.contains_key("extractor:audit"), "{report}");
    assert!(
        changes
            .keys()
            .any(|k| k.starts_with("binding:raw.Function:")),
        "{report}"
    );
}

#[test]
fn paired_raw_identity_can_change_subset_but_cannot_cross_projected_roots() {
    let r = Repo::new("root-identity");
    r.write("src/app.fn", "renamed 11 original\n");
    // The producer knows both inputs as raw.Function. The candidate binder is
    // applied independently, so its where clauses can change model membership.
    r.write("checks/model.siv",
        "metamodel Code { entity Function {complexity: Int} subset Simple of Function subset Complex of Function }");
    r.write(
        "siv/binder.siv",
        "binder app {
        bind raw.Function as Code.Function
        bind simple: raw.Function where complexity == 11 as Code.Simple
        bind complex: raw.Function where complexity == 15 as Code.Complex
    }",
    );
    let valid = r.run(&[], 0);
    assert_eq!(verdict(&valid, "code.preserve")["status"], "PASS");

    r.write(
        "checks/model.siv",
        "metamodel Code { entity Function {complexity: Int} entity Other {complexity: Int} }",
    );
    r.write(
        "siv/binder.siv",
        "binder app {
        bind simple: raw.Function where complexity == 11 as Code.Function
        bind complex: raw.Function where complexity == 15 as Code.Other
    }",
    );
    let err = r.run(&[], 3);
    assert_eq!(err["phase"], "binding", "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("different base types"),
        "{err}"
    );
    assert!(err.get("verdicts").is_none());
}

#[test]
fn deletion_and_reused_id_do_not_confer_membership_on_the_current_side() {
    let r = Repo::new("deletion");
    r.git(&["rm", "-q", "src/app.fn"]);
    let report = r.run(&["--staged"], 1);
    assert_eq!(verdict(&report, "code.preserve")["status"], "FAIL");
    assert_eq!(verdict(&report, "code.limit")["status"], "PASS");
    assert_eq!(report["extractors"][0]["entities"], 0);
    r.write("src/app.fn", "original 12\n");
    let report = r.run(&[], 1);
    assert_eq!(verdict(&report, "code.preserve")["status"], "FAIL");
    assert_eq!(verdict(&report, "code.ratchet")["status"], "PASS");
    assert_eq!(report["extractors"][0]["entities"], 1);
    // The same path and ID now describe a distinct entity on the current side.
    // A physical SARIF annotation there would blame an unrelated line.
    let finding = &verdict(&report, "code.preserve")["findings"][0];
    assert_eq!(finding["tuple_snapshots"], serde_json::json!(["previous"]));
    assert_eq!(finding["source_file"], "src/app.fn");
    assert_eq!(finding["line"], 1);
    let human = r.cmd(env!("CARGO_BIN_EXE_siv"), &["run"]);
    assert_eq!(human.status.code(), Some(1), "{human:?}");
    assert!(
        String::from_utf8_lossy(&human.stdout).contains("[previous]"),
        "{human:?}"
    );
    let out = r.cmd(env!("CARGO_BIN_EXE_siv"), &["--format", "sarif", "run"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let sarif: Value = serde_json::from_slice(&out.stdout).unwrap();
    let result = &sarif["runs"][0]["results"][0];
    assert_eq!(result["ruleId"], "code.preserve");
    assert!(result["locations"][0].get("physicalLocation").is_none());
    assert_eq!(
        result["properties"]["siv.tupleSnapshots"],
        serde_json::json!(["previous"])
    );
    assert_eq!(
        result["properties"]["siv.previousLocation"],
        serde_json::json!({"sourceFile":"src/app.fn","line":1})
    );
}

#[test]
fn baseline_maintenance_for_ordinary_rules_can_select_temporal_inputs_explicitly() {
    let r = Repo::new("baseline-against");
    r.write("siv/runtime.toml", "[extractors.audit]\ntargets=['src']\n");
    r.write("src/app.fn", "renamed 16 original\n");
    let path = r.0.join("siv/baselines/code.limit.json");
    let maintain = |action, reference: &[&str]| {
        r.cmd(
            env!("CARGO_BIN_EXE_siv"),
            &[&["baseline", action, "--rule", "code.limit"][..], reference].concat(),
        )
    };
    assert_eq!(maintain("freeze", &[]).status.code(), Some(3));
    assert!(!path.exists());
    let created = maintain("freeze", &["--against", "main"]);
    assert!(created.status.success(), "{created:?}");
    let frozen = fs::read(&path).unwrap();
    r.write("src/app.fn", "renamed 14 original\n");
    assert_eq!(
        maintain("prune", &["--against", "missing"]).status.code(),
        Some(3)
    );
    assert_eq!(fs::read(&path).unwrap(), frozen);
    r.write("siv/runtime.toml", &RUNTIME.replace("main", "missing"));
    let removed = maintain("prune", &["--against", "HEAD"]);
    assert!(removed.status.success(), "{removed:?}");
    assert!(!path.exists());
}

#[test]
fn temporal_rules_cannot_grant_themselves_standing_baselines() {
    let r = Repo::new("permission");
    for clause in [
        "allow baseline",
        "allow baseline when f.complexity <= baseline.f.complexity",
    ] {
        r.write(
            "checks/rules.siv",
            &RULES.replace(
                "summary \"No regression\"",
                &format!("{clause}\n summary \"No regression\""),
            ),
        );
        let report = r.run(&[], 3);
        assert!(
            report.to_string().contains("temporal rule cannot declare"),
            "{report}"
        );
    }
}

#[test]
fn a_ceiling_never_masks_a_regression_from_the_actual_review_base() {
    let r = Repo::new("ratchet");
    r.write(
        "checks/rules.siv",
        &RULES
            .replace(
                "allow baseline",
                "allow baseline when f.complexity <= baseline.f.complexity",
            )
            .replace("complexity <= 15", "complexity <= 10"),
    );
    let freeze = r.cmd(env!("CARGO_BIN_EXE_siv"), &["baseline", "freeze"]);
    assert!(freeze.status.success(), "{freeze:?}");
    let path = r.0.join("siv/baselines/code.limit.json");
    let first = fs::read(&path).unwrap();
    let saved: Value = serde_json::from_slice(&first).unwrap();
    let id = saved["entries"][0]["fingerprint"].as_str().unwrap();
    assert_eq!(saved["frozen"]["field"], "0.complexity");
    assert_eq!(saved["frozen"]["values"][id], 15);
    // Compare each candidate to the named revision, not the higher frozen value.
    for (base, rows) in [
        (
            12,
            &[
                (11, "BASELINED", "PASS", 0),
                (12, "BASELINED", "PASS", 0),
                (13, "BASELINED", "FAIL", 1),
                (15, "BASELINED", "FAIL", 1),
                (16, "FAIL", "FAIL", 1),
            ][..],
        ),
        (10, &[(13, "BASELINED", "FAIL", 1)][..]),
    ] {
        r.write("src/app.fn", &format!("original {base} original\n"));
        r.git(&["add", "src", "checks", "siv/baselines"]);
        r.git(&["commit", "-qm", "reviewed improvement"]);
        for &(current, debt, regression, exit) in rows {
            r.write("src/app.fn", &format!("original {current} original\n"));
            r.git(&["add", "src/app.fn"]);
            for args in [
                &["--against", "HEAD"][..],
                &["--against", "HEAD", "--staged"][..],
                &["--against", "HEAD", "--no-cache"][..],
            ] {
                let report = r.run(args, exit);
                assert_eq!(verdict(&report, "code.limit")["status"], debt);
                assert_eq!(verdict(&report, "code.ratchet")["status"], regression);
                assert_eq!(fs::read(&path).unwrap(), first);
            }
        }
    }
}

#[test]
fn temporal_debt_and_waivers_are_refused_while_ordinary_baselines_still_work() {
    let r = Repo::new("debt");
    r.write("src/app.fn", "renamed 16 original\n");
    let freeze = |rule: &str| {
        r.cmd(
            env!("CARGO_BIN_EXE_siv"),
            &["baseline", "freeze", "--rule", rule],
        )
    };
    let denied = freeze("code.ratchet");
    assert_eq!(denied.status.code(), Some(3), "{denied:?}");
    assert!(!r.0.join("siv/baselines/code.ratchet.json").exists());
    let allowed = freeze("code.limit");
    assert!(allowed.status.success(), "{allowed:?}");
    let report = r.run(&[], 1);
    assert_eq!(verdict(&report, "code.limit")["status"], "BASELINED");
    assert_eq!(verdict(&report, "code.ratchet")["status"], "FAIL");
    r.git(&["add", "src", "siv/baselines"]);
    fs::remove_file(r.0.join("siv/baselines/code.limit.json")).unwrap();
    let staged = r.run(&["--staged"], 1);
    assert_eq!(verdict(&staged, "code.limit")["status"], "BASELINED");
    assert_eq!(verdict(&r.run(&[], 1), "code.limit")["status"], "FAIL");
    r.write("siv/exceptions.siv",r#"exceptions app {
  except legacy on code.ratchet fingerprint "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" because "test"
}"#);
    let err = r.run(&[], 3);
    assert!(
        err["message"].as_str().unwrap().contains("temporal rule"),
        "{err}"
    );
}

#[test]
fn ordinary_domains_can_coexist_without_implicitly_creating_temporal_additions() {
    let r = Repo::new("mixed");
    r.write("siv/deps.toml","[rulesets]\nchecks={path='../checks'}\n[extractors]\naudit={path='../audit'}\npresent={path='../present'}\n");
    r.write(
        "siv/runtime.toml",
        &format!("{RUNTIME}\n[extractors.present]\ntargets=['settings']\n"),
    );
    r.write("present/siv.extractor.toml","[package]\nname='present'\nversion='1.0.0'\n[extractor]\ndependencies=[]\ncache_scope='per_file'\ncommand=['python3','-I','-B','report.py']\nfile_patterns=['**/*.conf']\n");
    r.write(
        "present/schema.siv",
        "metamodel data { entity Setting { complexity: Int } }",
    );
    r.write("present/report.py",r#"
import json,sys
target,=json.load(sys.stdin)['targets']
print(json.dumps({"kind":"entity","type":"data.Setting","id":"setting","attrs":{"complexity":18},"source_file":target["path"]}))
"#);
    r.write("settings/a.conf", "18");
    r.write(
        "checks/model.siv",
        "metamodel Code {entity Function {complexity: Int} entity Setting {complexity: Int}}",
    );
    r.write(
        "siv/binder.siv",
        "binder app { bind functions: raw.Function as Code.Function bind settings: data.Setting as Code.Setting }",
    );
    r.write("checks/rules.siv",&format!("{RULES}\nrule code.config on Code {{ summary \"Setting\" docs \"setting.md\" invariant {{ for s: Setting assert s.complexity < 18 }} }}"));
    r.write(
        "siv/ruleset.siv",
        "ruleset app { use code.ratchet use code.preserve use code.config }",
    );
    let report = r.run(&["--profile"], 1);
    assert_eq!(verdict(&report, "code.ratchet")["status"], "PASS");
    assert_eq!(verdict(&report, "code.config")["status"], "FAIL");
    let historical: Vec<_> = report["profile"]["solver_queries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|q| q["kind"] == "bound_class")
        .filter_map(|q| q["subject"].as_str())
        .filter(|s| s.starts_with("previous:"))
        .collect();
    assert_eq!(historical, ["previous:app.functions"]);
    r.write("siv/ruleset.siv", "ruleset app { use code.ratchet }");
    for bindings in [
        "bind raw.Function as Code.Function bind data.Setting as Code.Function",
        "bind data.Setting as Code.Function",
    ] {
        r.write("siv/binder.siv", &format!("binder app {{ {bindings} }}"));
        let err = r.run(&[], 3);
        assert!(
            err["message"]
                .as_str()
                .unwrap()
                .contains("temporal producers"),
            "{err}"
        );
    }
}

#[test]
fn unsupported_modes_cannot_fall_back_to_a_normal_run() {
    let r = Repo::new("unsupported");
    for flag in ["--govern", "--invalidate-cache"] {
        let out = r.cmd(env!("CARGO_BIN_EXE_siv"), &["run", "--staged", flag]);
        assert!(!out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("--staged"));
    }
    let out = r.local(
        Command::new(env!("CARGO_BIN_EXE_siv"))
            .env("GITHUB_EVENT_NAME", "pull_request")
            .env("GITHUB_EVENT_PATH", "outer-ci-event.json")
            .args(["run", "--govern", "--against", "HEAD"]),
    );
    assert!(!out.status.success(), "{out:?}");
    let text = format!(
        "{} {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(text.contains("temporal"), "{text}");
    r.write(
        "siv/runtime.toml",
        &format!("{RUNTIME}\n[ingest.local]\nschema='manual.siv'\n"),
    );
    r.write(
        "manual.siv",
        "metamodel manual { entity Setting { value: Int } }",
    );
    r.git(&["add", "siv/runtime.toml", "manual.siv"]);
    let err = r.run(&["--staged"], 3);
    assert!(err["message"].as_str().unwrap().contains("manual"), "{err}");
}

#[test]
fn staged_ordinary_rules_use_the_index_without_ingest_or_cache_state() {
    let r = Repo::new("ordinary");
    r.write(
        "checks/rules.siv",
        &RULES[RULES.find("rule code.limit").unwrap()..],
    );
    r.write("siv/ruleset.siv", "ruleset app { use code.limit }");
    ordinary_extractor(&r);
    r.write("src/app.fn", "original 16\n");
    // Even an accidentally tracked store is outside staged verification.
    r.write(".siv/cache/facts.db", "invalid");
    r.write(".siv/data/ingest.db", "invalid");
    r.git(&["add", "-f", "siv", "src", "checks", "audit", ".siv"]);
    let tree = r.git(&["write-tree"]);
    r.write("src/app.fn", "original 12\n");
    let report = r.run(&["--staged"], 1);
    assert_eq!(verdict(&report, "code.limit")["status"], "FAIL");
    assert_eq!(report["snapshots"]["staged_tree"], tree);
    assert!(report["snapshots"]["base_commit"].is_null());
    assert_eq!(
        r.run(&["--staged", "--against", "HEAD"], 3)["phase"],
        "arguments"
    );
}

#[test]
fn invalid_previous_facts_fail_before_evaluation_even_when_candidate_is_valid() {
    let r = Repo::new("previous-schema");
    r.write("src/app.fn", "new 12 original\n");
    r.write(
        "audit/extract.py",
        &EXTRACT.replace(
            "seen[name]=value",
            "seen[name]=value; result['fact']['attrs'].clear()",
        ),
    );
    let err = r.run(&[], 3);
    assert_eq!(err["phase"], "extraction");
    assert!(
        err["message"].as_str().unwrap().contains("complexity"),
        "{err}"
    );
    assert!(err.get("verdicts").is_none());
}

#[test]
fn repeated_shared_nodes_produce_one_temporal_correspondence() {
    let r = Repo::new("shared-node");
    r.write(
        "siv/runtime.toml",
        &RUNTIME.replace("['src']", "['src','lib']"),
    );
    r.write(
        "audit/extract.py",
        &EXTRACT.replace("\"source_file\":path", "\"source_file\":\"\""),
    );
    r.write("lib/module.fn", "original 15 original\n");
    r.git(&["add", "."]);
    r.git(&["commit", "-qm", "two scopes share an identity"]);
    for path in ["src/app.fn", "lib/module.fn"] {
        r.write(path, "renamed 13 original\n");
    }
    let report = r.run(&["--against", "HEAD"], 0);
    assert_eq!(verdict(&report, "code.preserve")["status"], "PASS");
    r.write("lib/module.fn", "renamed 13\n");
    let err = r.run(&["--against", "HEAD"], 3);
    assert_eq!(err["phase"], "extraction");
    assert!(
        err["message"].as_str().unwrap().contains("across targets"),
        "{err}"
    );
}

#[test]
fn cache_revalidates_both_file_sets_and_never_reuses_a_verdict() {
    let r = Repo::new("paired-cache");
    r.write("src/app.fn", "original 12 original\n");
    r.git(&["commit", "-qam", "lower limit on topic"]);
    r.write("src/app.fn", "original 14 original\n");
    let run = |args: &[&str], code, hits| {
        let report = r.run(&[&["--profile"][..], args].concat(), code);
        let profile = &report["profile"]["extractors"][0];
        assert_eq!(profile["cache_hits"], hits, "{profile}");
        assert_eq!(profile["scopes_extracted"], 1 - hits, "{profile}");
        report["verdicts"].clone()
    };
    let cold = run(&[], 0, 0);
    assert_eq!(cold, run(&[], 0, 1));
    // Candidate bytes unchanged, only the reference changed.
    let against_head = run(&["--against", "HEAD"], 1, 0);
    assert_eq!(against_head, run(&["--against", "HEAD"], 1, 1));
    assert_eq!(
        against_head,
        run(&["--against", "HEAD", "--no-cache"], 1, 0)
    );
    assert_eq!(cold, run(&["--no-cache"], 0, 0));
    assert_eq!(against_head, run(&["--against", "HEAD"], 1, 1));
    r.write("src/app.fn", "original 11 original\n");
    run(&["--against", "HEAD"], 0, 0);
    run(&["--against", "HEAD"], 0, 1);
    // Keep facts, change the rule. The new violation must still surface.
    r.write("checks/rules.siv", &RULES.replace("<= 15", "<= 10"));
    let changed = run(&["--against", "HEAD"], 1, 1);
    assert_eq!(
        changed,
        run(&["--against", "HEAD", "--invalidate-cache"], 1, 0)
    );
    assert_eq!(changed, run(&["--against", "HEAD"], 1, 1));
    run(
        &["--against", "HEAD", "--invalidate-cache", "--no-cache"],
        1,
        0,
    );
    run(&["--against", "HEAD"], 1, 0);
    run(&["--against", "HEAD"], 1, 1);
    for args in [
        &["cache", "clear", "--extractor", "audit"][..],
        &["cache", "clear"],
    ] {
        let cleared = r.cmd(env!("CARGO_BIN_EXE_siv"), args);
        assert!(cleared.status.success(), "{cleared:?}");
        run(&["--against", "HEAD"], 1, 0);
        run(&["--against", "HEAD"], 1, 1);
    }
}

#[test]
fn cached_previous_model_is_bound_and_validated_again() {
    let r = Repo::new("paired-dangling");
    r.write(
        "audit/schema.siv",
        "metamodel raw { entity Function { complexity: Int } relation Function.calls(Function) }",
    );
    r.write(
        "checks/model.siv",
        "metamodel Code { entity Function { complexity: Int } relation Function.calls(Function) }",
    );
    r.write("siv/binder.siv","binder app { bind raw.Function as Code.Function bind relation raw.Function.calls as Code.Function.calls }");
    // An abort has no profile. Count launches outside the package and target so
    // the marker cannot change either input fingerprint.
    r.write("audit/extract.py",&format!(r#"{EXTRACT}
with (pathlib.Path(__file__).resolve().parents[1] / "launches").open("ab") as log:
    log.write(b"x")
print(json.dumps({{"snapshot":"previous","fact":{{"kind":"relation","name":"raw.Function.calls","from":"original","to":"gone"}}}}))
"#));
    for (args, launches) in [(&[][..], 1), (&[][..], 1), (&["--no-cache"][..], 2)] {
        let report = r.run(args, 3);
        assert_eq!(fs::read(r.0.join("launches")).unwrap().len(), launches);
        assert_eq!(report["phase"], "binding", "{report}");
        assert!(
            report["message"]
                .as_str()
                .unwrap()
                .contains("previous snapshot"),
            "{report}"
        );
        assert!(report.get("verdicts").is_none());
    }
}

#[test]
fn invalid_extractor_output_has_a_named_fixture_report_for_test_and_certify() {
    let r = Repo::new("fixture-report");
    r.write(
        "audit/l2/fixtures/rename/input/current/app.fn",
        "renamed 10 absent\n",
    );
    r.write(
        "audit/l2/fixtures/rename/input/previous/app.fn",
        "original 15\n",
    );
    r.write("audit/l2/fixtures/rename/expected.facts.jsonl", "");
    for (command, status) in [("test", "passed"), ("certify", "certified")] {
        let out = r.cmd(
            env!("CARGO_BIN_EXE_siv"),
            &["--format", "json", command, "audit"],
        );
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report[status], false);
        let fixture = &report["fixtures"][0];
        assert_eq!(fixture["size"], "rename");
        assert_eq!(fixture["passed"], false);
        assert!(
            fixture["detail"].as_str().unwrap().contains("absent"),
            "{report}"
        );
    }
}

fn ordinary_extractor(r: &Repo) {
    r.write("audit/siv.extractor.toml", "[package]\nname='audit'\nversion='1.0.0'\n[extractor]\ndependencies=[]\ncache_scope='per_target'\ncommand=['python3','-I','-B','extract.py']\nfile_patterns=['*.fn']\n");
    r.write(
        "audit/extract.py",
        r#"
import json,pathlib,sys
target,=json.load(sys.stdin)["targets"]
path,=target["files"]
name,value,*_=pathlib.Path(path).read_text().split()
print(json.dumps({"kind":"entity","type":"raw.Function","id":name,
           "attrs":{"complexity":int(value)},"source_file":path,"line":1}))
"#,
    );
    r.write("siv/runtime.toml", "[extractors.audit]\ntargets=['src']\n");
}

#[test]
fn staged_l2_uses_local_artifacts_only_for_the_indexed_backend_and_evidence() {
    check_l2_script("l2", "checks/backends/limit/check.py", "check.py");
}

#[test]
fn staged_l2_project_arguments_follow_content_across_checkouts() {
    check_l2_script("l2-project", "tools/check.py", "tools/check.py");
}

fn check_l2_script(name: &str, backend: &str, argument: &str) {
    let r = Repo::new(name);
    ordinary_extractor(&r);
    r.write(
        "checks/rules.siv",
        r#"opaque rule code.limit on Code { summary "Limit" reason "External" docs "limit.md" }"#,
    );
    r.write("siv/ruleset.siv", "ruleset app { use code.limit }");
    r.write(
        "checks/backends/limit/backend.toml",
        &r#"
id="limit"
rule="code.limit"
kind="formal"
regime="exact_static"
cacheable=true
command=["python3","check.py"]
timeout_ms=10000
"#
        .replace("check.py", argument),
    );
    let script = r#"import json, sys
failed = False
for e in json.load(sys.stdin)["entities"]:
    if e["attrs"]["complexity"] > 15:
        failed = True
        print(json.dumps({"kind":"finding","entity_id":e["id"],"message":"over limit"}))
print(json.dumps({"kind":"done","status":"fail" if failed else "pass"}))
"#;
    r.write(backend, script);
    let cases = "checks/l2/scenarios/examples.siv";
    let suite = r#"
scenario okay on Code expect pass { Function a {complexity: 15} }
scenario over on Code expect { code.limit: fail } { Function a {complexity: 16} }
"#;
    r.write(cases, suite);
    // A file named like the interpreter cannot shadow a bare PATH invocation.
    r.write("checks/backends/limit/python3", "unrelated package file");
    r.git(&["add", "audit", "checks", "siv", backend]);
    let package = r.0.join("checks");
    let test = r.outside(&["test", package.to_str().unwrap()]);
    assert!(test.status.success(), "{test:?}");
    let certify = r.outside(&["certify", package.to_str().unwrap()]);
    assert!(certify.status.success(), "{certify:?}");
    let tier = |staged: bool, hit: bool| {
        let mut args = vec!["run", "--format", "json"];
        if staged {
            args.push("--staged");
        }
        let out = r.outside(&args);
        assert!(out.status.success(), "{out:?}");
        let doc = serde_json::from_slice(&out.stdout).unwrap();
        let rule = verdict(&doc, "code.limit");
        assert_eq!(rule["backends"][0]["cache_hit"], hit, "{doc}");
        rule["l2_tier"].clone()
    };
    assert_eq!(tier(false, false), "empirical");
    assert_eq!(tier(false, true), "empirical");
    assert_eq!(tier(true, false), "empirical");
    r.write(backend, &format!("{script}# different program bytes\n"));
    assert_eq!(tier(false, false), "uncertified");
    assert_eq!(tier(true, false), "empirical");
    r.git(&["add", backend]);
    r.write(backend, script);
    assert_eq!(tier(true, false), "uncertified");
    assert_eq!(tier(false, false), "empirical");
    r.write(cases, &suite.replace("16", "18"));
    r.git(&["add", backend, cases]);
    r.write(cases, suite);
    assert_eq!(tier(true, false), "uncertified");
    assert_eq!(tier(false, true), "empirical");
}

#[test]
fn staged_formal_backend_uses_the_indexed_project_script_from_any_cwd() {
    let r = Repo::new("staged-formal-fallback");
    ordinary_extractor(&r);
    r.write(
        "checks/rules.siv",
        r#"opaque rule code.limit on Code { summary "Limit" reason "External" docs "limit.md" }"#,
    );
    r.write("siv/ruleset.siv", "ruleset app { use code.limit }");
    r.write(
        "checks/backends/limit/backend.toml",
        r#"
id="limit"
rule="code.limit"
kind="formal"
regime="exact_static"
command=["python3","tools/report.py","models"]
timeout_ms=10000
"#,
    );
    let helper = "tools/report.py";
    r.write("models/input.txt", "indexed");
    r.write(
        helper,
        r#"import json, pathlib, sys
assert pathlib.Path("tools/report.py").resolve() == pathlib.Path(__file__).resolve()
assert sys.argv[1] == "models"
assert (pathlib.Path(sys.argv[1]) / "input.txt").read_text() == "indexed"
assert json.load(sys.stdin)["entities"]
print(json.dumps({"kind":"done","status":"pass"}))
"#,
    );
    r.git(&["add", "."]);
    r.write(helper, "raise ValueError('working tree only')");
    r.write("models/input.txt", "local");
    let out = r.outside(&["run", "--format", "json", "--staged"]);
    assert!(out.status.success(), "{out:?}");

    #[cfg(unix)]
    {
        fs::rename(r.0.join("models"), r.0.join("local-models")).unwrap();
        std::os::unix::fs::symlink(r.0.join("local-models"), r.0.join("models")).unwrap();
        r.git(&["add", "models"]);
        let err = r.run(&["--staged"], 3);
        assert_eq!(err["phase"], "snapshot", "{err}");
        assert!(err["message"].as_str().unwrap().contains("models"), "{err}");
        r.git(&["restore", "--staged", "models"]);
        fs::remove_file(r.0.join("models")).unwrap();
        fs::rename(r.0.join("local-models"), r.0.join("models")).unwrap();
        r.write("models/input.txt", "indexed");
        r.git(&["add", "models"]);
        fs::remove_file(r.0.join(helper)).unwrap();
        std::os::unix::fs::symlink(r.0.join("audit/extract.py"), r.0.join(helper)).unwrap();
        r.git(&["add", helper]);
        let err = r.run(&["--staged"], 3);
        assert_eq!(err["phase"], "snapshot", "{err}");
    }
}

#[cfg(unix)]
#[test]
fn staged_extractor_directory_arguments_follow_the_verifier_working_directory() {
    use std::os::unix::fs::symlink;
    let r = Repo::new("extractor-directory");
    let manifest = fs::read_to_string(r.0.join("audit/siv.extractor.toml")).unwrap();
    r.write(
        "audit/siv.extractor.toml",
        &manifest.replace("'extract.py']", "'extract.py','models']"),
    );
    r.write(
        "audit/extract.py",
        &format!("{EXTRACT}\nassert sys.argv[1] == 'models'\nassert pathlib.Path('models/input.txt').read_text() == 'indexed'\n"),
    );
    r.write("audit/models/input.txt", "package");
    r.write("shared/input.txt", "indexed");
    symlink("shared", r.0.join("models")).unwrap();
    r.git(&["add", "."]);
    r.write("shared/input.txt", "local");
    assert_eq!(r.run(&["--staged"], 0)["status"], "completed");
    fs::remove_file(r.0.join("models")).unwrap();
    symlink(r.0.join("shared"), r.0.join("models")).unwrap();
    r.git(&["add", "models"]);
    let err = r.run(&["--staged"], 3);
    assert_eq!(err["phase"], "snapshot", "{err}");
    assert!(err["message"].as_str().unwrap().contains("models"), "{err}");
}

#[test]
fn temporal_explanation_resolves_witness_values_via_pairs_in_both_directions() {
    let r = Repo::new("explain");
    r.write("src/app.fn", "renamed 16 original\noriginal 3\n");
    r.write("siv/ruleset.siv", "ruleset app { use code.ratchet }");
    for (domain, guard, witness) in [
        ("previous.Function", "exists(h)", "original"),
        ("Function", "exists(previous.h)", "renamed"),
    ] {
        r.write("checks/rules.siv", &format!(r#"
temporal rule code.ratchet on Code {{
  summary "No regression"
  docs "ratchet.md"
  invariant {{ for f: Function when f.complexity > 10 forbid exists h: {domain} where ({guard} and h.complexity > previous.h.complexity) }}
}}
"#));
        let plain = r.run(&["--jobs", "1"], 1);
        let report = r.run(&["--profile", "--jobs", "2", "--explain"], 1);
        let findings = &verdict(&report, "code.ratchet")["findings"];
        assert_eq!(
            findings[0]["fingerprint"],
            verdict(&plain, "code.ratchet")["findings"][0]["fingerprint"]
        );
        assert_eq!(report["profile"]["extractors"][0]["cache_hits"], 1);
        assert_eq!(report["projection_skipped"], false);
        assert_eq!(
            verdict(&report, "code.ratchet")["backends"][0]["cache_hit"],
            false
        );
        assert_eq!(
            findings[0]["evidence"]["quantifiers"][0]["matches"],
            serde_json::json!([
                {"entity_id": witness, "values":{"previous.complexity":15, "complexity":16}}
            ]),
            "{report}"
        );
    }
}

#[cfg(unix)]
#[test]
fn staged_relative_solver_uses_the_index_without_running_an_unstaged_replacement() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new("staged-solver");
    r.write(
        "siv/runtime.toml",
        &format!("{RUNTIME}\n[solver]\nbinary='./solver'\n"),
    );
    r.write("solver", "#!/bin/sh\nexec z3 \"$@\"\n");
    fs::set_permissions(r.0.join("solver"), fs::Permissions::from_mode(0o755)).unwrap();
    r.git(&["add", "siv/runtime.toml", "solver"]);
    r.write("solver", "#!/bin/sh\nexit 9\n");
    let report = r.run(&["--staged"], 0);
    assert_eq!(report["l1"]["status"], "pass");
    let local = r.run(&[], 3);
    assert_eq!(local["l1"]["status"], "error");
}

#[cfg(unix)]
#[test]
fn project_relative_solver_uses_one_root_for_check_run_and_certify() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new("solver-root");
    ordinary_extractor(&r);
    r.write(
        "checks/rules.siv",
        &RULES[RULES.find("rule code.limit").unwrap()..],
    );
    r.write("siv/ruleset.siv", "ruleset app { use code.limit }");
    r.write(
        "checks/l2/scenarios/examples.siv",
        "scenario okay on Code expect pass { Function a {complexity: 15} }
         scenario over on Code expect { code.limit: fail } { Function a {complexity: 16} }",
    );
    r.write(
        "siv/runtime.toml",
        "[extractors.audit]\ntargets=['src']\n[solver]\nbinary='./tools/solver'\n",
    );
    r.write(
        "tools/solver",
        "#!/bin/sh\ntouch \"$0.used\"\nexec z3 \"$@\"\n",
    );
    fs::set_permissions(r.0.join("tools/solver"), fs::Permissions::from_mode(0o755)).unwrap();
    r.git(&["add", "siv", "checks", "audit", "tools"]);
    let package = r.0.join("checks");
    let marker = r.0.join("tools/solver.used");
    for args in [
        &["check", "--strict"][..],
        &["run"],
        &["certify", package.to_str().unwrap()],
    ] {
        let out = r.outside(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert!(marker.exists(), "{args:?} did not call the project solver");
        fs::remove_file(&marker).unwrap();
    }
    // A cached result for the old wrapper must not hide its replacement.
    r.write("tools/solver", "#!/bin/sh\nexit 9\n");
    let local = r.outside(&["run", "--format", "json"]);
    assert_eq!(local.status.code(), Some(3), "{local:?}");
    let staged = r.outside(&["run", "--staged", "--format", "json"]);
    assert!(staged.status.success(), "{staged:?}");
    assert!(!marker.exists());
}

#[test]
fn l1_identity_distinguishes_snapshot_mode_even_for_the_same_assertion() {
    let r = Repo::new("l1-identity");
    let ordinary = RULES[RULES.find("rule code.limit").unwrap()..].replace("allow baseline", "");
    r.write("siv/ruleset.siv", "ruleset app { use code.limit }");
    for rule in [
        ordinary.to_owned(),
        format!("temporal {ordinary}"),
        ordinary.to_owned(),
    ] {
        r.write("checks/rules.siv", &rule);
        let first = r.run(&["--profile"], 0);
        let second = r.run(&[], 0);
        let prior = first["profile"]["solver_queries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|q| {
                q["kind"] == "bound_class"
                    && q["subject"].as_str().unwrap().starts_with("previous:")
            });
        assert_eq!(prior, rule.starts_with("temporal "), "{first}");
        assert_eq!(first["l1"]["cache_hit"], false, "{first}");
        assert_eq!(second["l1"]["cache_hit"], true, "{second}");
        assert_eq!(second["projection_skipped"], false);
    }
}

#[test]
fn empty_base_cannot_hide_a_conflict_on_the_historical_fusion() {
    let r = Repo::new("historical-fusion");
    r.git(&["switch", "main"]);
    r.write("src/app.fn", "");
    r.git(&["commit", "-qam", "empty historical population"]);
    r.git(&["switch", "-qc", "review"]);
    r.write("src/app.fn", "new 1\n");
    r.write(
        "checks/model.siv",
        "metamodel Code { entity Function {complexity: Int} entity Alias {complexity: Int} }",
    );
    r.write(
        "siv/binder.siv",
        "binder app { bind both: raw.Function as Code.Function, Code.Alias }",
    );
    r.write("siv/ruleset.siv", "ruleset app { use code.a use code.b }");
    r.write(
        "checks/rules.siv",
        r#"
      temporal rule code.a on Code { summary "One" docs "a.md"
        invariant { for a: previous.Function assert previous.a.complexity > 0 } }
      temporal rule code.b on Code { summary "Two" docs "b.md"
        invariant { for b: previous.Alias assert previous.b.complexity <= 0 } }
    "#,
    );
    let out = r.cmd(env!("CARGO_BIN_EXE_siv"), &["check", "--scope", "2"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("previous:app.both"),
        "{out:?}"
    );
    let report = r.run(&[], 1);
    assert_eq!(report["l1"]["status"], "fail", "{report}");
    for name in ["code.a", "code.b"] {
        assert_eq!(verdict(&report, name)["entities_evaluated"], 0);
    }
}

#[test]
fn staged_dependencies_are_indexed_or_pinned_before_loading_packages() {
    let r = Repo::new("deps-outside");
    let indexed = fs::read_to_string(r.0.join("siv/deps.toml")).unwrap();
    for (kind, name) in [
        ("rulesets", "checks"),
        ("extractors", "audit"),
        ("presets", "shared"),
    ] {
        r.write(
            "siv/deps.toml",
            &format!("[{kind}]\n{name}={{path='{}'}}\n", r.0.join(name).display()),
        );
        r.git(&["add", "siv/deps.toml"]);
        r.write("siv/deps.toml", &indexed);
        let err = r.run(&["--staged"], 3);
        assert_eq!(err["phase"], "snapshot", "{err}");
        let msg = err["message"].as_str().unwrap();
        assert!(msg.contains(name) && msg.contains("relative"), "{msg}");
        assert!(err.get("verdicts").is_none());
    }
    r.write(
        "siv/deps.toml",
        "[rulesets]\nchecks={git='https://example.invalid/policy',rev='main'}\n",
    );
    r.git(&["add", "siv/deps.toml"]);
    let err = r.run(&["--staged"], 3);
    assert!(
        err["message"].as_str().unwrap().contains("full commit SHA"),
        "{err}"
    );

    // A normal working-tree run still accepts a local absolute path.
    r.write(
        "siv/deps.toml",
        &indexed.replace("../checks", &r.0.join("checks").to_string_lossy()),
    );
    let report = r.run(&[], 0);
    assert_eq!(report["status"], "completed");
}

#[cfg(unix)]
#[test]
fn staged_verifier_links_must_stay_in_the_snapshot_even_for_nested_helpers() {
    use std::os::unix::fs::symlink;
    let r = Repo::new("linked-policy");
    let exceptions = r.0.join("siv/exceptions.siv");
    r.write("shared/exceptions.siv", "exceptions app {}");
    symlink("../shared/exceptions.siv", &exceptions).unwrap();
    r.write("shared/flag", "1");
    let manifest = r.0.join("audit/siv.extractor.toml");
    let syntax = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        syntax.replace("dependencies=[]", "dependencies=['../helpers']"),
    )
    .unwrap();
    let nested = r.0.join("helpers/link");
    let named_like_cache = r.0.join("helpers/.siv");
    fs::create_dir(nested.parent().unwrap()).unwrap();
    symlink("../shared/flag", &nested).unwrap();
    // The repository may contain unrelated links that are not verifier inputs.
    symlink(r.0.join("shared/flag"), r.0.join("unrelated")).unwrap();
    r.git(&["add", "."]);
    r.write("shared/exceptions.siv", "invalid unstaged change");
    assert_eq!(r.run(&["--staged"], 0)["status"], "completed");
    r.write("shared/exceptions.siv", "exceptions app {}");

    let ceiling = r.0.join("siv/baselines/code.limit.json");
    fs::create_dir_all(ceiling.parent().unwrap()).unwrap();
    r.write("shared/ceiling.json", "{}");
    for (link, file) in [
        (&exceptions, "exceptions.siv"),
        (&ceiling, "ceiling.json"),
        (&nested, "flag"),
        (&named_like_cache, "flag"),
    ] {
        let original = fs::read_link(link).ok();
        if original.is_some() {
            fs::remove_file(link).unwrap();
        }
        symlink(r.0.join("shared").join(file), link).unwrap();
        r.git(&["add", "."]);
        let err = r.run(&["--staged"], 3);
        assert_eq!(err["phase"], "snapshot", "{err}");
        assert!(
            err["message"]
                .as_str()
                .unwrap()
                .contains("outside the Git snapshot"),
            "{err}"
        );
        assert!(err.get("verdicts").is_none());
        fs::remove_file(link).unwrap();
        if let Some(original) = original {
            symlink(original, link).unwrap();
        }
    }
}

#[test]
fn staged_git_dependencies_accept_full_pins_for_both_object_formats() {
    for format in ["sha1", "sha256"] {
        let r = Repo::new(&format!("pin-{format}"));
        r.git(&[
            "init",
            "-q",
            &format!("--object-format={format}"),
            "upstream",
        ]);
        for name in ["siv.ruleset.toml", "model.siv", "rules.siv"] {
            fs::copy(
                r.0.join("checks").join(name),
                r.0.join("upstream").join(name),
            )
            .unwrap();
        }
        r.git(&["-C", "upstream", "add", "."]);
        r.git(&["-C", "upstream", "commit", "-qm", "pinned"]);
        let rev = r.git(&["-C", "upstream", "rev-parse", "HEAD"]);
        let pin = |revision: &str| {
            r.write("siv/deps.toml", &format!(
                "[rulesets]\nchecks={{git='{}',rev='{revision}'}}\n[extractors]\naudit={{path='../audit'}}\n",
                r.0.join("upstream").display()
            ));
            r.git(&["add", "siv/deps.toml"]);
        };
        pin(&rev);
        assert_eq!(r.run(&["--staged"], 0)["status"], "completed");
        pin(&rev[..12]);
        assert_eq!(r.run(&["--staged"], 3)["phase"], "snapshot");
        if format == "sha256" {
            // The prefix looks like a complete SHA-1 and Git can resolve it.
            pin(&rev[..40]);
            let err = r.run(&["--staged"], 3);
            assert!(
                err["message"].as_str().unwrap().contains("pinned commit"),
                "{err}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn staged_commands_cover_sibling_scripts_and_project_fallback_files() {
    use std::os::unix::fs::symlink;
    let r = Repo::new("command-file");
    let manifest = fs::read_to_string(r.0.join("audit/siv.extractor.toml")).unwrap();
    for (name, arg) in [
        ("tools/emit.py", "../tools/emit.py"),
        ("fallback.py", "fallback.py"),
    ] {
        r.write("sibling.py", EXTRACT);
        r.write(name, EXTRACT);
        r.write(
            "audit/siv.extractor.toml",
            &manifest.replace("extract.py", arg),
        );
        r.git(&["add", "."]);
        r.write(name, "raise RuntimeError('unstaged script')");
        assert_eq!(r.run(&["--staged"], 0)["status"], "completed");
        fs::remove_file(r.0.join(name)).unwrap();
        symlink(r.0.join("sibling.py"), r.0.join(name)).unwrap();
        r.git(&["add", "."]);
        let err = r.run(&["--staged"], 3);
        assert_eq!(err["phase"], "snapshot", "{err}");
        assert!(
            err["message"]
                .as_str()
                .unwrap()
                .contains("outside the Git snapshot"),
            "{err}"
        );
        fs::remove_file(r.0.join(name)).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn staged_relative_solver_symlink_must_resolve_in_the_indexed_repository() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let r = Repo::new("staged-solver-link");
    r.write(
        "siv/runtime.toml",
        &format!("{RUNTIME}\n[solver]\nbinary='./tools/solver'\n"),
    );
    r.write("tools/entry", "#!/bin/sh\nexec z3 \"$@\"\n");
    let entry = r.0.join("tools/entry");
    let link = r.0.join("tools/solver");
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("entry", &link).unwrap();
    r.git(&["add", "siv/runtime.toml", "tools"]);
    r.write("tools/entry", "#!/bin/sh\nexit 11\n");
    assert_eq!(r.run(&["--staged"], 0)["l1"]["status"], "pass");

    fs::remove_file(&link).unwrap();
    symlink(&entry, &link).unwrap();
    r.git(&["add", "tools/solver"]);
    let err = r.run(&["--staged"], 3);
    assert_eq!(err["phase"], "snapshot", "{err}");
    assert!(
        err["message"].as_str().unwrap().contains("./tools/solver"),
        "{err}"
    );
    assert!(err.get("verdicts").is_none());
}
