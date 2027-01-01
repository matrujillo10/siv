//! Reject a malformed subject before a binder filter can hide a violation.
use serde_json::Value;
use siv_store::FactStore;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const SCHEMA: &str = "metamodel source { entity Job { active: Bool cost: Int note?: String } }";
const VALID: &str = r#"{"kind":"entity","type":"source.Job","id":"good","attrs":{"active":true,"cost":3,"note":null},"source_file":"data/jobs.jsonl","line":1}
{"kind":"entity","type":"source.Job","id":"bad","attrs":{"active":true,"cost":30},"source_file":"data/jobs.jsonl","line":2}
"#;

struct Project(PathBuf);
impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Project {
    fn new(tag: &str) -> Self {
        let p =
            Self(std::env::temp_dir().join(format!("siv-contract-{tag}-{}", std::process::id())));
        let _ = fs::remove_dir_all(&p.0);
        p.write("pkg/siv.ruleset.toml","[package]\nname='jobs'\nversion='1.0.0'\n[ruleset]\nmetamodel='model.siv'\nrules=['limit.siv']\n");
        p.write("pkg/model.siv", "metamodel M { entity Job { cost: Int } }");
        p.write(
            "pkg/limit.siv",
            r#"rule jobs.limit on M {
            summary "Bound cost" docs "limit.md"
            invariant { for j: Job assert j.cost <= 10 }
        }"#,
        );
        p.write("siv/deps.toml", "[rulesets]\njobs={path='../pkg'}\n");
        p.write(
            "siv/binder.siv",
            "binder jobs { bind active_jobs: source.Job where active == true as M.Job }",
        );
        p.write("siv/ruleset.siv", "ruleset project { use jobs.limit }");
        p.write("data/jobs.jsonl", VALID);
        p
    }
    fn write(&self, name: &str, contents: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    fn cli(&self, args: &[&str], code: i32) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_siv"))
            .current_dir(&self.0)
            .args(["--format", "json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"))
    }
    fn automatic(&self) {
        self.write(
            "siv/extractors/jobs/siv.extractor.toml",
            r#"[package]
name='jobs-source'
version='1.0.0'
[extractor]
dependencies=[]
cache_scope='directory'
file_patterns=['**/*.jsonl']
command=['python3','emit.py']
"#,
        );
        self.write(
            "siv/extractors/jobs/emit.py",
            "import sys\nsys.stdin.read()\nprint(open('data/jobs.jsonl').read())\n",
        );
        self.write("siv/runtime.toml", "[extractors.jobs]\ntargets=['data']\n");
    }
}
fn rejected(report: &Value) {
    let text = report.to_string();
    for reason in ["data/jobs.jsonl:2", "bad", "active"] {
        assert!(text.contains(reason), "{text}");
    }
    assert!(report.get("verdicts").is_none(), "{text}");
}

#[test]
fn automatic_and_warm_rows_are_checked_before_where() {
    let p = Project::new("warm");
    p.automatic();
    assert!(p.cli(&["run"], 3).to_string().contains("schema.siv"));
    p.write("siv/extractors/jobs/schema.siv", SCHEMA);
    p.cli(&["run"], 1);
    let store = FactStore::open_project(&p.0).unwrap();
    store
        .connection()
        .execute(
            "UPDATE raw_entities SET attrs_json='{\"cost\":30}' WHERE id='bad'",
            [],
        )
        .unwrap();
    drop(store);
    rejected(&p.cli(&["run"], 3));
    p.cli(&["run", "--no-cache"], 1);
    p.write(
        "data/jobs.jsonl",
        &VALID.replace("\"active\":true,\"cost\":30", "\"cost\":30"),
    );
    for args in [&["run"][..], &["run", "--no-cache"]] {
        rejected(&p.cli(args, 3));
    }
    let store = FactStore::open_project(&p.0).unwrap();
    let rows = store.load_all_entities().unwrap();
    assert_eq!(
        rows.iter().find(|e| e.id == "bad").unwrap().attrs["active"],
        true
    );
}

#[test]
fn manual_contract_required_and_failed_replacement_keeps_prior_scope() {
    let p = Project::new("manual");
    let ingest = ["ingest", "data/jobs.jsonl"];
    assert!(
        p.cli(&ingest, 3)
            .to_string()
            .contains("siv/ingest/manual.siv")
    );
    assert!(!FactStore::ingest_db_path(&p.0).exists());
    p.write("siv/ingest/manual.siv", SCHEMA);
    p.cli(&ingest, 0);
    p.cli(&["run"], 1);
    p.write(
        "data/jobs.jsonl",
        &VALID.replace("\"active\":true,\"cost\":30", "\"cost\":30"),
    );
    rejected(&p.cli(&ingest, 3));
    p.cli(&["run"], 1);
    p.write("siv/ingest/manual.siv", &SCHEMA.replace("note?:", "note:"));
    assert!(p.cli(&["run"], 3).to_string().contains("note"));
    fs::remove_file(p.0.join("siv/ingest/manual.siv")).unwrap();
    assert!(
        p.cli(&["run"], 3)
            .to_string()
            .contains("siv/ingest/manual.siv")
    );
}

#[test]
fn manual_short_relations_must_resolve_uniquely_and_local_types_ignore_record_order() {
    let p = Project::new("relations");
    let a = "metamodel A { entity Job {} entity Group {} relation Job.in_group(Group) }";
    let b = a.replace("metamodel A", "metamodel B");
    let rel = r#"{"kind":"relation","name":"Job.in_group","from":"j","to":["g"],"source_file":"x","line":1}
{"kind":"entity","type":"A.Job","id":"j","source_file":"x","line":2}
{"kind":"entity","type":"A.Group","id":"g","source_file":"x","line":3}"#;
    let ingest = ["ingest", "data/jobs.jsonl"];
    p.write("siv/ingest/manual.siv", a);
    p.write("data/jobs.jsonl", rel);
    p.cli(&ingest, 0);
    p.write("siv/ingest/manual.siv", &format!("{a}\n{b}"));
    assert!(p.cli(&ingest, 3).to_string().contains("ambiguous"));
    let canonical = rel.replace("Job.in_group", "A.Job.in_group");
    p.write("data/jobs.jsonl", &canonical);
    p.cli(&ingest, 0);
    p.write("data/jobs.jsonl", &canonical.replace("A.Group", "B.Group"));
    assert!(p.cli(&ingest, 3).to_string().contains("expects target"));
}

#[test]
fn create_extractor_skill_examples_form_a_working_package() {
    let p = Project::new("skill");
    let guide = include_str!("../../../skills/create-extractor/SKILL.md");
    let block = |marker: &str| {
        guide
            .split_once(marker)
            .unwrap()
            .1
            .split_once("\n```")
            .unwrap()
            .0
    };
    p.write("siv/extractors/sample/schema.siv", block("```siv\n"));
    p.write(
        "siv/extractors/sample/siv.extractor.toml",
        block("```toml\n"),
    );
    p.write("siv/extractors/sample/src/extract.py", block("```python\n"));
    p.write(
        "siv/extractors/sample/src/siv_extractor.py",
        include_str!("../../../sdk/python/siv_extractor.py"),
    );
    p.write("siv/runtime.toml", "[extractors.sample]\ntargets=['src']\n");
    p.write("pkg/model.siv","metamodel M { entity File { path: String } entity Job { name: String } relation File.defines(Job) }");
    p.write("siv/binder.siv","binder jobs { bind py.Module as M.File bind py.Function as M.Job bind relation py.Module.defines as M.File.defines }");
    p.write("pkg/limit.siv",r#"rule jobs.limit on M { summary "No legacy definitions" docs "limit.md" invariant { for f: File, j: Job forbid f.defines(j) and j.name == "legacy" } }"#);
    p.write(
        "src/service.py",
        "def process():\n    def legacy(): pass\n    return legacy\n",
    );
    for _ in 0..2 {
        let clean = p.cli(&["run"], 0);
        assert_eq!(clean["extractors"][0]["entities"], 2);
        assert_eq!(clean["extractors"][0]["relations"], 1);
    }
    p.write("src/service.py", "async def legacy(): pass\n");
    let failed = p.cli(&["run"], 1);
    assert_eq!(
        failed["verdicts"][0]["findings"].as_array().unwrap().len(),
        1
    );
    p.write("src/service.py", "def broken(:\n");
    assert_eq!(p.cli(&["run"], 3)["phase"], "extraction");
}

#[test]
fn explicit_schema_preserves_non_filename_ids_and_rejects_ambiguous_paths() {
    let p = Project::new("custom");
    let ingest = ["ingest", "data/jobs.jsonl", "--extractor", "ci/coverage"];
    let config = "[ingest.'ci/coverage']\nschema='siv/schemas/jobs.siv'\n";
    p.write("siv/schemas/jobs.siv", SCHEMA);
    assert!(p.cli(&ingest, 3).to_string().contains("runtime.toml"));
    p.write("siv/runtime.toml", config);
    let resolved = p.cli(&["binder", "--resolved"], 0);
    let producer = &resolved["binding_sources"]["entities"]["source.Job"];
    assert_eq!(producer["alias"], "ci/coverage");
    assert_eq!(producer["manual"], true);
    assert_eq!(producer["name"], "source.Job");
    p.cli(&ingest, 0);
    p.cli(&["run"], 1);
    p.write("siv/runtime.toml", "");
    p.cli(&["run"], 3);
    p.write("siv/runtime.toml", config);
    p.cli(&["run"], 1);
    p.write(
        "siv/runtime.toml",
        &config.replace("siv/schemas", "../siv/schemas"),
    );
    p.cli(&ingest, 3);
    p.write("siv/runtime.toml", &config.replace("ci/coverage", "jobs"));
    p.write("siv/ingest/jobs.siv", SCHEMA);
    assert!(p.cli(&ingest, 3).to_string().contains("already declared"));
}

#[test]
fn manual_reference_types_do_not_supply_or_emit_the_referenced_entity() {
    let p = Project::new("manual-reference");
    p.write(
        "siv/runtime.toml",
        "[ingest.edges]\nschema='siv/schemas/edges.siv'\nreference_types=['source.Job']\n",
    );
    p.write(
        "siv/schemas/edges.siv",
        "metamodel source { entity Job {} entity Team {} relation Team.owns(Job) }",
    );
    p.write("siv/ingest/manual.siv", SCHEMA);
    p.cli(&["ingest", "data/jobs.jsonl"], 0);
    p.write(
        "data/edges.jsonl",
        r#"{"kind":"entity","type":"source.Job","id":"other","source_file":"x","line":1}"#,
    );
    let ingest = ["ingest", "data/edges.jsonl", "--extractor", "edges"];
    p.cli(&ingest, 3);
    p.write(
        "data/edges.jsonl",
        r#"{"kind":"entity","type":"source.Team","id":"t","source_file":"x","line":1}
{"kind":"relation","name":"Team.owns","from":"t","to":"good","source_file":"x","line":2}"#,
    );
    p.cli(&ingest, 0);
    p.cli(&["run"], 1);
}

#[test]
fn agent_guide_tracks_producer_changes_without_a_binder_edit() {
    let p = Project::new("guide-pins");
    for id in ["frontend", "backend"] {
        p.write(&format!("siv/ingest/{id}.siv"), SCHEMA);
    }
    let guide = p.0.join("rules.siv.md");
    for id in ["frontend", "backend"] {
        p.write(
            "siv/runtime.toml",
            &format!("[binding_sources]\n'source.Job'='{id}'\n"),
        );
        assert_eq!(p.cli(&["emit-rules", "--check"], 1)["status"], "STALE");
        p.cli(&["emit-rules"], 0);
        let text = fs::read_to_string(&guide).unwrap();
        assert!(
            text.contains(&format!("uses ingest {id:?} for source.Job")),
            "{text}"
        );
        p.cli(&["emit-rules", "--check"], 0);
    }
}

#[test]
fn independent_preflight_and_execution_failures_abort_before_projection() {
    let p = Project::new("failure-batch");
    p.automatic();
    p.write("siv/extractors/jobs/schema.siv", SCHEMA);
    p.write(
        "siv/extractors/slow/siv.extractor.toml",
        r#"[package]
name='other-package'
version='1.0.0'
[extractor]
dependencies=[]
cache_scope='per_file'
file_patterns=['**/*.jsonl']
command=['python3','emit.py']
"#,
    );
    p.write(
        "siv/extractors/slow/schema.siv",
        "metamodel Other { entity Task {} }",
    );
    p.write(
        "siv/extractors/slow/emit.py",
        "import sys\nsys.stdin.read()\n",
    );
    // A previous PASS must never substitute for a failed execution.
    p.write("data/jobs.jsonl", VALID.lines().next().unwrap());
    let runtime = "[extractors.slow]\ntargets=['data']\n[extractors.jobs]\ntargets=['data']\n";
    p.write("siv/runtime.toml", runtime);
    p.cli(&["run"], 0);
    p.write("siv/runtime.toml", &runtime.replace("'data'", "'missing'"));
    let check = |report: &Value, phase: &str| {
        assert_eq!(report["phase"], phase, "{report}");
        assert_eq!(report["status"], "aborted");
        assert_eq!(
            report["diagnostics"].as_array().unwrap().len(),
            2,
            "{report}"
        );
        assert_eq!(report["diagnostics"][0]["extractor"], "jobs");
        assert_eq!(report["diagnostics"][1]["extractor"], "slow");
        for field in ["verdicts", "stale_exceptions", "passed", "baselined"] {
            assert!(report.get(field).is_none());
        }
    };
    check(&p.cli(&["run"], 3), "preflight");
    p.write(
        "siv/extractors/jobs/emit.py",
        "import sys\nsys.stdin.read()\nraise SystemExit('cannot parse')\n",
    );
    p.write(
        "siv/extractors/slow/emit.py",
        "import time\ntime.sleep(60)\n",
    );
    p.write(
        "siv/runtime.toml",
        &runtime.replace("[extractors.slow]", "[extractors.slow]\ntimeout_ms=100"),
    );
    for args in [&["run"][..], &["run", "--profile"], &["run", "--no-cache"]] {
        let doc = p.cli(args, 3);
        check(&doc, "extraction");
        assert_eq!(
            doc["diagnostics"][1]["timeout_key"],
            "extractors.slow.timeout_ms"
        );
        let text = doc["message"].as_str().unwrap();
        for fragment in [
            "[extractors.jobs]",
            "cannot parse",
            "other-package",
            "siv/runtime.toml",
            "extractors.slow.timeout_ms",
        ] {
            assert!(text.contains(fragment), "{text}");
        }
    }
    let human = Command::new(env!("CARGO_BIN_EXE_siv"))
        .current_dir(&p.0)
        .arg("run")
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(3));
    assert!(human.stdout.is_empty());
    let errors = String::from_utf8(human.stderr).unwrap();
    assert!(
        errors.contains("cannot parse") && errors.contains("extractors.slow.timeout_ms"),
        "{errors}"
    );
    p.automatic();
    p.write("siv/runtime.toml", runtime);
    p.write(
        "siv/extractors/slow/emit.py",
        "import sys\nsys.stdin.read()\n",
    );
    p.write("data/jobs.jsonl", VALID);
    p.cli(&["run"], 1);
}
