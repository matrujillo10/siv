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
cache_scope='per_target'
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
    rejected(&p.cli(&["run"], 3)); // bypass does not repair or replace the cached batch.
    p.cli(&["run", "--invalidate-cache"], 1);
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

fn add_peer(p: &Project, name: &str) {
    p.write(
        &format!("siv/extractors/{name}/siv.extractor.toml"),
        &format!(
            "[package]\nname='{name}'\nversion='1.0.0'\n\
             [extractor]\ndependencies=[]\ncache_scope='per_file'\n\
             file_patterns=['**/*.jsonl']\ncommand=['python3','emit.py']\n"
        ),
    );
    p.write(
        &format!("siv/extractors/{name}/schema.siv"),
        &format!("metamodel {name} {{ entity Task {{}} }}"),
    );
}

#[test]
fn extractor_batches_overlap_but_are_bounded_and_preserve_reports() {
    let p = Project::new("concurrent-jobs");
    p.automatic();
    p.write("siv/extractors/jobs/schema.siv", SCHEMA);
    let mut runtime = "[extractors.jobs]\ntargets=['data']\n".to_owned();
    for name in ["second", "third"] {
        runtime.push_str(&format!("[extractors.{name}]\ntargets=['data']\n"));
        add_peer(&p, name);
    }
    p.write("siv/runtime.toml", &runtime);
    // Synchronize on files rather than asserting a latency bound. The first
    // two programs must be alive together. The third starts in the next batch.
    for name in ["jobs", "second", "third"] {
        p.write(
            &format!("siv/extractors/{name}/emit.py"),
            r#"from pathlib import Path
import sys, time
sys.stdin.read()
name = Path(__file__).parent.name
if Path('barrier').exists():
    Path(name + '.start').touch(exist_ok=False)
    if name == 'third':
        if not all(Path(i + '.done').exists() for i in ['jobs', 'second']):
            sys.exit('third extractor started before the first batch was collected')
    else:
        peer = 'jobs' if name == 'second' else 'second'
        deadline = time.monotonic() + 10
        while not Path(peer + '.start').exists():
            if time.monotonic() > deadline:
                sys.exit('no concurrent peer')
            time.sleep(0.01)
    Path(name + '.done').touch()
if name == 'jobs':
    print(Path('data/jobs.jsonl').read_text())
"#,
        );
    }
    let serial = p.cli(&["run", "--jobs", "1"], 1);
    p.write("barrier", "");
    // A cold check must still use both slots for the full first batch.
    let cold = p.cli(&["run", "--jobs", "2", "--invalidate-cache"], 1);
    assert_eq!(cold, serial);
    for name in ["jobs", "second", "third"] {
        for suffix in ["start", "done"] {
            fs::remove_file(p.0.join(format!("{name}.{suffix}"))).unwrap();
        }
    }
    // Refresh each extractor without invalidating L1. Both slots should
    // go to extraction on a consistency cache hit.
    p.write("data/jobs.jsonl", &format!("{VALID}\n"));
    let mut parallel = p.cli(&["run", "--jobs", "2"], 1);
    // All scopes ran, yet their actual output did not change. Both the
    // solver and the raw violation evidence are eligible for replay.
    let verify_replay = |value: &mut Value| {
        assert_eq!(value["l1"]["cache_hit"], true);
        assert_eq!(value["projection_skipped"], true);
        value["l1"]["cache_hit"] = false.into();
        value["projection_skipped"] = false.into();
        let backend = &mut value["verdicts"][0]["backends"][0];
        assert_eq!(backend["cache_hit"], true);
        backend["cache_hit"] = false.into();
    };
    verify_replay(&mut parallel);
    assert_eq!(parallel, serial);
    for name in ["jobs", "second", "third"] {
        assert!(p.0.join(format!("{name}.done")).exists());
    }
    // A warm run with a different limit must not start any of these programs.
    let mut warm = p.cli(&["run", "--jobs", "3", "--profile"], 1);
    for stats in warm["profile"]["extractors"].as_array().unwrap() {
        assert_eq!(stats["cache_hits"], 1);
    }
    warm.as_object_mut().unwrap().remove("profile");
    assert_eq!(serial["l1"]["cache_hit"], false);
    verify_replay(&mut warm);
    assert_eq!(warm, serial);
}

#[test]
fn zero_extractor_jobs_are_rejected_by_the_cli() {
    for command in [
        &["run"][..],
        &["baseline", "freeze"],
        &["baseline", "prune"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_siv"))
            .args(command)
            .args(["--jobs", "0"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&out.stderr).contains("--jobs"));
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
    for args in [
        &["run"][..],
        &["run", "--jobs", "1"],
        &["run", "--jobs", "2", "--profile"],
        &["run", "--no-cache"],
    ] {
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
    // Repair only the second producer. Its new results can be cached even
    // though the first producer still prevents any verdict.
    p.write("siv/runtime.toml", runtime);
    p.write(
        "siv/extractors/slow/emit.py",
        "import sys\nsys.stdin.read()\n",
    );
    p.write("data/jobs.jsonl", VALID);
    let partial = p.cli(&["run", "--jobs", "2", "--invalidate-cache"], 3);
    assert_eq!(partial["diagnostics"].as_array().unwrap().len(), 1);
    assert_eq!(partial["diagnostics"][0]["extractor"], "jobs");
    assert!(partial.get("verdicts").is_none());
    p.automatic();
    p.write("siv/runtime.toml", runtime);
    let repaired = p.cli(&["run", "--profile"], 1);
    let extractors = repaired["profile"]["extractors"].as_array().unwrap();
    assert_eq!(extractors.len(), 2);
    assert_eq!(extractors[0]["cache_hits"], 0);
    assert_eq!(extractors[1]["cache_hits"], 1);
}

#[test]
fn extraction_modes_separate_reads_invalidation_and_storage_for_both_scopes() {
    for kind in ["per_target", "per_file"] {
        let p = Project::new(kind);
        p.automatic();
        p.write("siv/extractors/jobs/schema.siv", SCHEMA);
        let manifest = "siv/extractors/jobs/siv.extractor.toml";
        let contents = fs::read_to_string(p.0.join(manifest)).unwrap();
        p.write(manifest, &contents.replace("per_target", kind));
        p.write("siv/ingest/manual.siv", SCHEMA);
        p.write(
            "siv/binder.siv",
            "binder jobs { bind jobs.source.Job as M.Job bind manual.source.Job as M.Job }",
        );
        p.write(
            "manual.jsonl",
            &VALID
                .replace("good", "manual-good")
                .replace("bad", "manual-bad"),
        );
        p.cli(&["ingest", "manual.jsonl"], 0);
        let durable = FactStore::ingest_db_path(&p.0);
        let saved = fs::read(&durable).unwrap();
        let db = FactStore::default_db_path(&p.0);
        let run = |flags: &[&str], expected: (u64, u64, usize)| {
            let v = p.cli(&[&["run", "--profile"][..], flags].concat(), 1);
            let profile = &v["profile"]["extractors"][0];
            assert_eq!(profile["cache_hits"], expected.0, "{v}");
            assert_eq!(profile["scopes_extracted"], expected.1, "{v}");
            assert_eq!(
                v["verdicts"][0]["findings"].as_array().unwrap().len(),
                expected.2
            );
            assert_eq!(fs::read(&durable).unwrap(), saved);
        };
        run(&["--no-cache"], (0, 1, 2));
        assert!(!db.exists());
        run(&[], (0, 1, 2));
        run(&[], (1, 0, 2));
        let cached = fs::read(&db).unwrap();
        // Manual violation still fires after the automatic violation is fixed.
        p.write("data/jobs.jsonl", &VALID.replace("30", "5"));
        run(&["--no-cache"], (0, 1, 1));
        assert_eq!(fs::read(&db).unwrap(), cached);
        p.write("data/jobs.jsonl", VALID);
        run(&[], (1, 0, 2));
        run(&["--invalidate-cache"], (0, 1, 2));
        run(&[], (1, 0, 2));
        run(&["--no-cache", "--invalidate-cache"], (0, 1, 2));
        assert_eq!(
            FactStore::open(&db)
                .unwrap()
                .stats()
                .unwrap()
                .total_entities,
            0
        );
        run(&[], (0, 1, 2));
        run(&[], (1, 0, 2));
        p.write(manifest, &contents.replace("per_target", "directory"));
        let old = p.cli(&["run", "--invalidate-cache"], 3);
        assert!(old.to_string().contains("per_target"), "{old}");
        assert_eq!(
            FactStore::open(&db)
                .unwrap()
                .stats()
                .unwrap()
                .total_entities,
            2
        );
    }
}

#[test]
fn malformed_cached_payload_requires_explicit_recovery_and_never_echoes_its_contents() {
    let p = Project::new("corrupt-payload");
    p.automatic();
    p.write("siv/extractors/jobs/schema.siv", SCHEMA);
    p.cli(&["run"], 1);
    let db = FactStore::default_db_path(&p.0);
    FactStore::open(&db)
        .unwrap()
        .connection()
        .execute(
            "UPDATE raw_entities SET attrs_json='\"DO_NOT_PRINT\"' WHERE id='bad'",
            [],
        )
        .unwrap();
    for _ in 0..2 {
        let v = p.cli(&["run"], 3);
        assert!(v.get("verdicts").is_none());
        let message = v.to_string();
        for word in [
            "jobs-source",
            "scope",
            "data",
            "bad",
            "attrs_json",
            "--invalidate-cache",
        ] {
            assert!(message.contains(word), "{message}");
        }
        assert!(!message.contains("DO_NOT_PRINT"));
        p.cli(&["run", "--no-cache"], 1);
    }
    p.cli(&["run", "--invalidate-cache"], 1);
    p.cli(&["run"], 1);
}

#[test]
fn warm_verdict_tracks_forwarded_inputs_without_disclosing_values() {
    let p = Project::new("env");
    p.automatic();
    p.write("siv/extractors/jobs/schema.siv", SCHEMA);
    p.write(
        "siv/runtime.toml",
        "[extractors.jobs]\ntargets=['data']\npass_env=['JOB_MODE']\n",
    );
    p.write(
        "siv/extractors/jobs/emit.py",
        r#"import json, os, sys
sys.stdin.read()
changed = (os.getenv("TZ") == "Etc/GMT+1" or os.getenv("LANG") == "POSIX" or
           os.getenv("LANGUAGE") == "fr" or os.getenv("LC_MESSAGES") == "POSIX" or
           os.getenv("SIV_JOB_INPUT") == "large" or "JOB_MODE" in os.environ or
           "GLOBAL_JOB_MODE" in os.environ or "FILTERED_JOB_MODE" in os.environ)
print(json.dumps({"kind":"entity","type":"source.Job","id":"job",
                  "attrs":{"active":True,"cost":30 if changed else 3},
                  "source_file":"data/jobs.jsonl","line":1}))
"#,
    );
    const VALUE: &str = "test-only-value-not-for-reports";
    let command = |name: &str, value: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_siv"));
        cmd.current_dir(&p.0)
            .env("TZ", "UTC")
            .env("LANG", "C")
            .env("LANGUAGE", "en")
            .env("LC_MESSAGES", "C")
            .env("SIV_JOB_INPUT", "small")
            .env("SIV_SUBPROCESS_ENV_PASSTHROUGH", "GLOBAL_JOB_MODE")
            .env_remove("GLOBAL_JOB_MODE")
            .env_remove("JOB_MODE")
            .env_remove("FILTERED_JOB_MODE")
            .env(name, value);
        cmd
    };
    let run = |name: &str, value: &str, forced: bool, exit: i32| {
        let mut cmd = command(name, value);
        cmd.args(["--format", "json", "run", "--profile"]);
        if forced {
            cmd.arg("--no-cache");
        }
        let output = cmd.output().unwrap();
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains(VALUE));
        }
        assert_eq!(output.status.code(), Some(exit), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    for (name, value) in [
        ("TZ", "Etc/GMT+1"),
        ("LANG", "POSIX"),
        ("LANGUAGE", "fr"),
        ("LC_MESSAGES", "POSIX"),
        ("SIV_JOB_INPUT", "large"),
        ("GLOBAL_JOB_MODE", VALUE),
        ("JOB_MODE", ""),
    ] {
        let initial = run("FILTERED_JOB_MODE", "a", false, 0);
        let inputs = &initial["profile"]["extractors"][0]["cache_env"];
        assert_eq!(inputs["JOB_MODE"], false);
        assert!(inputs.get("FILTERED_JOB_MODE").is_none());
        let warm = run("FILTERED_JOB_MODE", "b", false, 0);
        assert_eq!(warm["profile"]["extractors"][0]["cache_hits"], 1);
        let changed = run(name, value, false, 1);
        let row = &changed["profile"]["extractors"][0];
        assert_eq!(row["scopes_extracted"], 1, "{name}");
        assert_eq!(row["cache_env"][name], true);
        assert_eq!(changed["verdicts"], run(name, value, true, 1)["verdicts"]);
    }
    let output = command("JOB_MODE", VALUE)
        .args(["run", "--profile"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"JOB_MODE\" (set)"));
    assert!(!text.contains(VALUE));
    p.write(
        "siv/runtime.toml",
        &format!("[extractors.jobs]\ntargets=['data']\npass_env=['JOB_MODE={VALUE}']\n"),
    );
    assert!(
        run("JOB_MODE", VALUE, false, 3)
            .to_string()
            .contains("pass_env[0]")
    );
}

#[test]
fn output_schema_changes_refresh_automatic_scopes_even_outside_the_package_digest() {
    let p = Project::new("schema-refresh");
    p.automatic();
    // L2 fixtures are excluded from the package code hash. This isolates
    // schema identity from incidental invalidation by package file changes.
    let manifest = "siv/extractors/jobs/siv.extractor.toml";
    let mut contents = fs::read_to_string(p.0.join(manifest)).unwrap();
    contents.push_str("schema='l2/output.siv'\n");
    p.write(manifest, &contents);
    let path = "siv/extractors/jobs/l2/output.siv";
    let run = || p.cli(&["run", "--profile"], 1)["profile"]["extractors"][0].clone();
    p.write(path, SCHEMA);
    assert_eq!(run()["scopes_extracted"], 1);
    assert_eq!(run()["cache_hits"], 1);
    p.write(path, &SCHEMA.replace("note?:", "extra?: Bool note?:"));
    assert_eq!(run()["scopes_extracted"], 1);
    assert_eq!(run()["cache_hits"], 1);
    p.write(path, &SCHEMA.replace("note?:", "extra: Bool note?:"));
    let rejected = p.cli(&["run"], 3);
    assert_eq!(rejected["phase"], "extraction");
    assert!(rejected.to_string().contains("extra"));
    assert!(rejected.get("verdicts").is_none());
}

#[cfg(unix)]
#[test]
fn solver_and_extractor_share_jobs_without_publishing_after_an_abort() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::new("concurrent-solver");
    p.automatic();
    p.write("siv/extractors/jobs/schema.siv", SCHEMA);
    // Leave an incomplete batch after two jobs. Only the remaining
    // producer can rendezvous with Z3 under this two-job budget.
    for name in ["alpha", "beta"] {
        add_peer(&p, name);
        p.write(
            &format!("siv/extractors/{name}/emit.py"),
            "import sys\nsys.stdin.read()\n",
        );
    }
    let solver = p.0.join("probe-z3");
    p.write(
        "probe-z3",
        r#"#!/usr/bin/env python3
import os, sys, time
from pathlib import Path
root = Path(__file__).parent
if (root / 'sync').exists():
    (root / 'solver').touch()
    deadline = time.monotonic() + 10
    while not (root / 'producer').exists():
        if time.monotonic() > deadline:
            sys.exit('extractor did not start')
        time.sleep(0.01)
os.execvp('z3', ['z3', *sys.argv[1:]])
"#,
    );
    fs::set_permissions(&solver, fs::Permissions::from_mode(0o755)).unwrap();
    p.write(
        "siv/runtime.toml",
        &format!(
            "[solver]\nbinary='{}'\n[extractors.alpha]\ntargets=['data']\n[extractors.beta]\ntargets=['data']\n[extractors.jobs]\ntargets=['data']\n",
            solver.display()
        ),
    );
    p.write(
        "siv/extractors/jobs/emit.py",
        r#"from pathlib import Path
import sys, time
sys.stdin.read()
if Path('sync').exists():
    Path('producer').touch()
    deadline = time.monotonic() + 10
    while not Path('solver').exists():
        if time.monotonic() > deadline:
            sys.exit('solver did not start')
        time.sleep(0.01)
    if Path('abort').exists():
        sys.exit('fixture failure')
print(Path('data/jobs.jsonl').read_text())
"#,
    );
    let mut serial = p.cli(&["run", "--jobs", "1", "--profile"], 1);
    assert!(serial["profile"].get("l1_overlap_ms").is_none());
    serial.as_object_mut().unwrap().remove("profile");

    p.write("sync", "");
    p.write("abort", "");
    let failed = p.cli(&["run", "--jobs", "2", "--invalidate-cache"], 3);
    assert_eq!(failed["phase"], "extraction");
    assert!(
        failed["message"]
            .as_str()
            .unwrap()
            .contains("fixture failure")
    );
    assert!(p.0.join("solver").exists());
    for file in ["producer", "solver", "abort"] {
        fs::remove_file(p.0.join(file)).unwrap();
    }
    let mut retry = p.cli(&["run", "--jobs", "2", "--profile"], 1);
    let profile = &retry["profile"];
    assert_eq!(profile["l1_cache_hit"], false);
    let overlap = profile["l1_overlap_ms"].as_f64().unwrap();
    assert!(overlap > 0.);
    for stage in ["l1", "extraction"] {
        assert!(profile["stages"][stage].as_f64().unwrap() >= overlap);
    }
    retry.as_object_mut().unwrap().remove("profile");
    assert_eq!(retry, serial);
    let warm = p.cli(&["run", "--jobs", "2", "--profile"], 1);
    assert_eq!(warm["profile"]["l1_cache_hit"], true);
    assert!(warm["profile"].get("l1_overlap_ms").is_none());
}

#[test]
fn automatic_and_manual_owners_cannot_hide_a_violation_by_scope_order() {
    for scope in ["aaa", "zzz"] {
        let p = Project::new(scope);
        p.automatic();
        p.write("siv/extractors/jobs/schema.siv", SCHEMA);
        p.write("siv/ingest/jobs-source.siv", SCHEMA);
        p.write(
            "siv/binder.siv",
            "binder jobs { bind jobs.source.Job as M.Job }",
        );
        // Only the automatic producer supplies the model. Previously a manual
        // scope sorting before data hid the automatic row from the binder.
        p.cli(&["run"], 1);
        p.write(
            "manual.jsonl",
            &format!("{}\n", VALID.lines().nth(1).unwrap()),
        );
        let ingest = || {
            p.cli(
                &[
                    "ingest",
                    "manual.jsonl",
                    "--extractor",
                    "jobs-source",
                    "--scope",
                    scope,
                ],
                0,
            )
        };
        ingest();
        for args in [
            &["run"][..],
            &["run", "--no-cache"],
            &["run", "--invalidate-cache"],
        ] {
            let r = p.cli(args, 3);
            let msg = r["message"].as_str().unwrap();
            for part in ["jobs-source", "bad", scope, "data", "manual", "automatic"] {
                assert!(msg.contains(part), "{msg}");
            }
            assert!(r.get("verdicts").is_none());
        }
        p.write(
            "manual.jsonl",
            &VALID
                .replace("bad", "manual-bad")
                .replace("good", "manual-good"),
        );
        ingest();
        let r = p.cli(&["run"], 1);
        assert_eq!(r["verdicts"][0]["findings"][0]["entity_id"], "bad");
    }
}

#[test]
fn same_package_name_does_not_impose_another_producers_raw_type() {
    let p = Project::new("mixed-sources");
    p.automatic();
    p.write("siv/extractors/jobs/schema.siv", SCHEMA);
    p.write(
        "siv/ingest/jobs-source.siv",
        "metamodel other { entity Task { cost: Int } relation Task.calls(Task) }",
    );
    p.write(
        "pkg/model.siv",
        "metamodel M { entity Job { cost: Int } relation Job.calls(Job) }",
    );
    p.write(
        "siv/binder.siv",
        "binder jobs {
        bind jobs.source.Job as M.Job
        bind other.Task as M.Job
        bind relation other.Task.calls as M.Job.calls
    }",
    );
    // Manual Task and automatic Job share only a model type. Their raw
    // schemas remain separate even though the package names are identical.
    p.write(
        "manual.jsonl",
        r#"{"kind":"entity","type":"other.Task","id":"origin","attrs":{"cost":0}}
{"kind":"relation","name":"other.Task.calls","from":"origin","to":"bad"}
"#,
    );
    p.cli(
        &[
            "ingest",
            "manual.jsonl",
            "--extractor",
            "jobs-source",
            "--scope",
            "outgoing",
        ],
        0,
    );
    for args in [&["run"][..], &["run"], &["run", "--no-cache"]] {
        let r = p.cli(args, 1);
        assert_eq!(r["verdicts"][0]["findings"][0]["entity_id"], "bad");
    }
    // Each raw endpoint still has to resolve after assembling producers.
    p.write("data/jobs.jsonl", &VALID.replace("bad", "moved"));
    let r = p.cli(&["run"], 3);
    assert!(r["message"].as_str().unwrap().contains("missing"), "{r}");
}

#[test]
fn reference_only_change_revalidates_stored_manual_entities_even_if_unbound() {
    let p = Project::new("reference-change");
    let ingest = "[ingest.manual]\nschema='siv/schemas/input.siv'\n";
    p.write(
        "siv/schemas/input.siv",
        "metamodel source { entity Job { active: Bool cost: Int note?: String } entity Owner {} }",
    );
    p.write("siv/runtime.toml", ingest);
    p.write(
        "manual.jsonl",
        &format!(
            "{}\n{}\n",
            VALID.trim_end(),
            r#"{"kind":"entity","type":"source.Owner","id":"owner"}"#
        ),
    );
    p.cli(&["ingest", "manual.jsonl"], 0);
    // A predicate makes reuse rely on the complete projection key.
    p.write("siv/exceptions.siv",r#"exceptions project { except legacy on jobs.limit for active_jobs when cost == 30 because "legacy" }"#);
    p.cli(&["run"], 0);
    assert_eq!(p.cli(&["run"], 0)["projection_skipped"], true);
    p.write(
        "siv/runtime.toml",
        &format!("{ingest}reference_types=['source.Owner']\n"),
    );
    for args in [&["run"][..], &["run", "--no-cache"]] {
        let r = p.cli(args, 3);
        assert!(
            r["message"].as_str().unwrap().contains("source.Owner"),
            "{r}"
        );
        assert!(r.get("verdicts").is_none());
    }
    p.write("siv/runtime.toml", ingest);
    p.cli(&["run"], 0);
}
