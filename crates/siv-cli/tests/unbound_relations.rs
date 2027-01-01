//! A raw relation fact that reaches no relation and no `bind relation` source is dropped by the
//! projector. `siv run` reports it per name (JSON `unbound_relations`), warns in the human report
//! and in SARIF when the name is a near-miss of a binding or declared relation, and never changes
//! the verdicts or the exit code by itself (ADR-010 amendment 9).

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn siv_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siv"))
}

/// A project whose toy extractor (`sh emit.sh`) emits one relation fact named `rel`, and whose
/// rule needs `M.W.has_cc` bound from the raw source `toy.W.has_c`.
fn project(tag: &str, rel: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("siv_unbound_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let write = |path: &str, text: &str| {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    };
    write(
        "ex/siv.extractor.toml",
        "[package]\nname = \"toy\"\nversion = \"0.1.0\"\nlicense = \"Apache-2.0\"\n\n[extractor]\ndependencies = []\nschema = \"schema.siv\"\ncache_scope = \"per_target\"\nfile_patterns = [\"**/*.txt\"]\ncommand = [\"sh\", \"emit.sh\"]\n",
    );
    write(
        "ex/schema.siv",
        "metamodel toy {\n  entity W { name: String }\n  entity C { name: String }\n  relation W.has_c(C)\n  relation W.other(C)\n}\n",
    );
    write(
        "ex/emit.sh",
        &format!(
            "#!/bin/sh\ncat >/dev/null\n\
             echo '{{\"kind\":\"header\",\"schema_version\":1}}'\n\
             echo '{{\"kind\":\"entity\",\"id\":\"w1\",\"type\":\"toy.W\",\"attrs\":{{\"name\":\"w\"}},\"source_file\":\"data/a.txt\",\"line\":1}}'\n\
             echo '{{\"kind\":\"entity\",\"id\":\"c1\",\"type\":\"toy.C\",\"attrs\":{{\"name\":\"c\"}},\"source_file\":\"data/a.txt\",\"line\":2}}'\n\
             echo '{{\"kind\":\"relation\",\"name\":\"{rel}\",\"from\":\"w1\",\"to\":[\"c1\"],\"source_file\":\"data/a.txt\",\"line\":7}}'\n"
        ),
    );
    write("data/a.txt", "hello\n");
    write(
        "pkg/demo/metamodel.siv",
        "metamodel M {\n  entity W { name: String }\n  entity C { name: String }\n  relation W.has_cc(C)\n}\n",
    );
    write(
        "pkg/demo/rules/r.siv",
        "rule m.has_cc on M {\n  summary \"every W has a C\"\n  docs \"./r.md\"\n  invariant {\n    for w: W\n    assert exists c: C where w.has_cc(c)\n  }\n}\n",
    );
    write("pkg/demo/rules/r.md", "Every W has a C.\n");
    write(
        "pkg/demo/siv.ruleset.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nlicense = \"Apache-2.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/r.siv\"]\n",
    );
    write(
        "siv/deps.toml",
        "[rulesets]\ndemo = { path = \"../pkg/demo\" }\n\n[extractors]\ntoy = { path = \"../ex\" }\n",
    );
    write(
        "siv/runtime.toml",
        "[extractors.toy]\ntargets = [\"data\"]\n",
    );
    write(
        "siv/binder.siv",
        "binder b {\n  bind w: toy.W as M.W\n  bind c: toy.C as M.C\n  bind relation toy.W.has_c as M.W.has_cc\n}\n",
    );
    write("siv/ruleset.siv", "ruleset rs {\n  use m.has_cc\n}\n");
    root
}

fn run(root: &Path, format: Option<&str>) -> Output {
    let mut cmd = Command::new(siv_bin());
    cmd.arg("--project").arg(root);
    if let Some(f) = format {
        cmd.args(["--format", f]);
    }
    cmd.args(["run", "--static", "--no-cache"])
        .output()
        .unwrap()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "not JSON ({e}): {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn sarif_notifications(doc: &Value) -> Vec<Value> {
    doc["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn a_unique_short_relation_is_canonicalized_in_its_own_producer() {
    let root = project("short", "W.has_c");
    let out = run(&root, None);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("UNBOUND RELATION"));
    assert!(
        json(&run(&root, Some("json")))
            .get("unbound_relations")
            .is_none()
    );
    let notes = sarif_notifications(&json(&run(&root, Some("sarif"))));
    assert!(
        notes
            .iter()
            .all(|n| n["properties"]["kind"] != "unbound_relation")
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_qualified_spelling_binds_and_the_report_has_no_unbound_section() {
    let root = project("qualified", "toy.W.has_c");
    let out = run(&root, None);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(!stdout.contains("UNBOUND RELATION"), "{stdout}");
    assert!(
        json(&run(&root, Some("json")))
            .get("unbound_relations")
            .is_none()
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_unrelated_unused_relation_is_counted_in_json_but_not_warned_about() {
    // An extractor emits more relations than a project binds; that is normal and stays quiet.
    let root = project("unused", "toy.W.other");
    let out = run(&root, None);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("UNBOUND RELATION"), "{stdout}");
    let doc = json(&run(&root, Some("json")));
    assert_eq!(doc["unbound_relations"][0]["relation"], "toy.W.other");
    assert_eq!(doc["unbound_relations"][0]["facts"], 1);
    assert!(doc["unbound_relations"][0].get("suggestion").is_none());
    let out = run(&root, Some("sarif"));
    assert!(
        sarif_notifications(&json(&out))
            .iter()
            .all(|n| n["properties"]["kind"] != "unbound_relation")
    );
    let _ = fs::remove_dir_all(&root);
}

// Each file owns its own facts. The edge from a.txt points to the entity in b.txt,
// so validating references within one extractor output would reject a valid graph.
fn cross_file_project(tag: &str) -> PathBuf {
    let root = project(tag, "toy.W.has_c");
    fs::write(
        root.join("ex/siv.extractor.toml"),
        r#"[package]
name = "toy"
version = "0.1.0"
license = "Apache-2.0"

[extractor]
dependencies = []
schema = "schema.siv"
cache_scope = "per_file"
file_patterns = ["**/*.txt"]
command = ["python3", "emit.py"]
"#,
    )
    .unwrap();
    fs::write(
        root.join("ex/emit.py"),
        r#"import json, sys
print(json.dumps({"kind":"header","schema_version":1}))
for target in json.load(sys.stdin)["targets"]:
    with open(target["path"]) as facts:
        sys.stdout.write(facts.read())
"#,
    )
    .unwrap();
    fs::write(root.join("data/a.txt"), r#"{"kind":"entity","id":"w1","type":"toy.W","attrs":{"name":"w"},"source_file":"data/a.txt","line":1}
{"kind":"relation","name":"toy.W.has_c","from":"w1","to":["c1"],"source_file":"data/a.txt","line":2}
"#).unwrap();
    fs::write(root.join("data/b.txt"), r#"{"kind":"entity","id":"c1","type":"toy.C","attrs":{"name":"c"},"source_file":"data/b.txt","line":1}
"#).unwrap();
    fs::write(root.join("siv/ruleset.siv"), "ruleset rs { use m.no_cc }\n").unwrap();
    fs::write(root.join("pkg/demo/rules/r.md"), "A W must have no C.\n").unwrap();
    fs::write(
        root.join("pkg/demo/rules/r.siv"),
        r#"rule m.no_cc on M {
  summary "a W must have no C"
  docs "./r.md"
  invariant { for w: W, c: C forbid w.has_cc(c) }
}
"#,
    )
    .unwrap();
    root
}

fn profiled_run(root: &Path) -> Output {
    Command::new(siv_bin())
        .arg("--project")
        .arg(root)
        .args(["--format", "json", "run", "--static", "--profile"])
        .output()
        .unwrap()
}

#[test]
fn unused_relation_sample_is_stable_when_fact_order_changes() {
    let root = cross_file_project("sample_order");
    let a = root.join("data/a.txt");
    let b = root.join("data/b.txt");
    let original = fs::read_to_string(&a).unwrap();
    let edge = |file: &str, line: u32| {
        format!(
            "{}\n",
            serde_json::json!({
                "kind":"relation", "name":"toy.W.other", "from":"w1", "to":["c1"],
                "source_file":file, "line":line,
            })
        )
    };
    let later_file = fs::read_to_string(&b).unwrap() + &edge("data/b.txt", 1);
    fs::write(&b, later_file).unwrap();

    for (lines, reused) in [([7, 12], false), ([12, 7], true), ([12, 9], false)] {
        let [first, second] = lines.map(|n| edge("data/a.txt", n));
        fs::write(&a, original.clone() + &first + &second).unwrap();
        let cached = profiled_run(&root);
        let clean = run(&root, Some("json"));
        assert_eq!(json(&cached)["projection_skipped"], reused);
        for out in [cached, clean] {
            // The bound edge still violates m.no_cc. The unused edges
            // contribute just one summary with the same earliest location.
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            let doc = json(&out);
            assert_eq!(doc["verdicts"][0]["status"], "FAIL", "{doc}");
            assert_eq!(
                doc["unbound_relations"],
                serde_json::json!([{
                    "relation":"toy.W.other", "facts":3, "source_file":"data/a.txt",
                    "line":lines[0].min(lines[1]),
                }]),
                "{doc}"
            );
        }
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_forbidden_edge_resolves_across_per_file_outputs() {
    let root = cross_file_project("cross_file");
    let check = |cache_hits| {
        let out = profiled_run(&root);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let doc = json(&out);
        assert_eq!(
            doc["profile"]["extractors"][0]["cache_hits"], cache_hits,
            "{doc}"
        );
        assert_eq!(doc["verdicts"][0]["rule"], "m.no_cc");
        assert_eq!(doc["verdicts"][0]["status"], "FAIL");
        let findings = doc["verdicts"][0]["findings"].as_array().unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0]["tuple"], serde_json::json!(["w1", "c1"]));
    };
    check(0);
    check(2);

    // The target now comes from cache while the source and edge are re-extracted.
    let a = root.join("data/a.txt");
    let changed = fs::read_to_string(&a)
        .unwrap()
        .replace(r#""name":"w""#, r#""name":"edited""#);
    fs::write(a, changed).unwrap();
    check(1);

    // If only the destination disappears, the unchanged file still contributes
    // a cached edge. A fresh assembly must fail just like a clean extraction.
    let b = root.join("data/b.txt");
    let destination = fs::read(&b).unwrap();
    fs::remove_file(&b).unwrap();
    for out in [profiled_run(&root), run(&root, Some("json"))] {
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        let doc = json(&out);
        assert_eq!(doc["phase"], "binding", "{doc}");
        assert!(doc.get("verdicts").is_none(), "{doc}");
        let message = doc["message"].as_str().unwrap();
        for text in ["toy.W.has_c: 1 missing", "to 'c1'", "data/a.txt:2", "M.C"] {
            assert!(message.contains(text), "{message}");
        }
    }
    fs::write(&b, destination).unwrap();
    // Reintroducing a file can change the target inventory. Assert the
    // recovered finding first, then verify reuse on an unchanged target.
    let recovered = profiled_run(&root);
    assert_eq!(recovered.status.code(), Some(1), "{recovered:?}");
    assert_eq!(
        json(&recovered)["verdicts"][0]["findings"][0]["tuple"],
        serde_json::json!(["w1", "c1"])
    );
    check(2);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn omitting_the_only_binding_of_a_required_relation_is_an_error() {
    let root = cross_file_project("missing_binding");
    assert_eq!(profiled_run(&root).status.code(), Some(1));
    fs::write(
        root.join("siv/binder.siv"),
        "binder b { bind w: toy.W as M.W bind c: toy.C as M.C }\n",
    )
    .unwrap();
    for out in [
        profiled_run(&root),
        run(&root, Some("json")),
        Command::new(siv_bin())
            .arg("--project")
            .arg(&root)
            .args(["check", "--strict"])
            .output()
            .unwrap(),
    ] {
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        let message = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            message.contains("M.W.has_cc") && message.contains("m.no_cc"),
            "{out:?}"
        );
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn qualified_entity_and_relation_bindings_only_read_the_selected_producer() {
    let root = cross_file_project("qualified_producers");
    let extra = root.join("second");
    fs::create_dir(&extra).unwrap();
    for file in ["siv.extractor.toml", "schema.siv", "emit.py"] {
        fs::copy(root.join("ex").join(file), extra.join(file)).unwrap();
    }
    let manifest = extra.join("siv.extractor.toml");
    let package = fs::read_to_string(&manifest)
        .unwrap()
        .replace("name = \"toy\"", "name = \"extra\"");
    fs::write(manifest, package).unwrap();
    fs::create_dir(root.join("more")).unwrap();
    for f in ["a.txt", "b.txt"] {
        let contents = fs::read_to_string(root.join("data").join(f))
            .unwrap()
            .replace("w1", "w2")
            .replace("c1", "c2")
            .replace("data/", "more/");
        fs::write(root.join("more").join(f), contents).unwrap();
    }
    fs::write(
        root.join("siv/deps.toml"),
        r#"[rulesets]
demo = {path = "../pkg/demo"}
[extractors]
"left-side" = {path = "../ex"}
right = {path = "../second"}
"#,
    )
    .unwrap();
    fs::write(
        root.join("siv/runtime.toml"),
        r#"[extractors.left-side]
targets = ["data"]
[extractors.right]
targets = ["more"]
"#,
    )
    .unwrap();

    for (producer, id) in [(r#""left-side""#, "1"), ("right", "2")] {
        fs::write(
            root.join("siv/binder.siv"),
            format!(
                r#"binder b {{
  bind w: {producer}.toy.W as M.W
  bind c: {producer}.toy.C as M.C
  bind relation {producer}.toy.W.has_c as M.W.has_cc
}}"#
            ),
        )
        .unwrap();
        let out = profiled_run(&root);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let doc = json(&out);
        let verdict = &doc["verdicts"][0];
        let selected = if id == "1" { "left-side" } else { "right" };
        assert_eq!(
            verdict["extractors"],
            serde_json::json!([selected]),
            "{doc}"
        );
        assert_eq!(verdict["entities_evaluated"], 1, "{doc}");
        assert_eq!(verdict["findings"].as_array().unwrap().len(), 1);
        assert_eq!(
            verdict["findings"][0]["tuple"],
            serde_json::json!([format!("w{id}"), format!("c{id}")])
        );
        assert_eq!(doc["unbound_relations"][0]["facts"], 1);
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn supply_follows_subsets_and_seeded_relation_cycles_even_with_no_edges() {
    let root = cross_file_project("supply_cycle");
    let model = "metamodel M {
      entity W { name: String }
      subset Special of W
      entity C { name: String }
      relation W.has_cc(C)
      relation W.intermediate(C)
    }";
    fs::write(root.join("pkg/demo/metamodel.siv"), model).unwrap();
    let binder = "binder b {
      bind w: toy.W as M.Special
      bind c: toy.C as M.C
      bind relation M.W.intermediate as M.W.has_cc
      bind relation M.W.has_cc as M.W.intermediate
      bind relation toy.W.has_c as M.W.intermediate
    }";
    fs::write(root.join("siv/binder.siv"), binder).unwrap();
    let out = run(&root, Some("json"));
    assert_eq!(out.status.code(), Some(1), "{out:?}");

    // The producer still declares the relation. It just emits no edge today.
    let path = root.join("data/a.txt");
    let contents = fs::read_to_string(&path).unwrap();
    fs::write(path, format!("{}\n", contents.lines().next().unwrap())).unwrap();
    let out = run(&root, Some("json"));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(json(&out)["verdicts"][0]["status"], "PASS");

    // Two model implications do not supply each other without a producer.
    fs::write(
        root.join("siv/binder.siv"),
        binder.replace("bind relation toy.W.has_c as M.W.intermediate", ""),
    )
    .unwrap();
    let out = run(&root, Some("json"));
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(
        json(&out)["message"]
            .as_str()
            .unwrap()
            .contains("M.W.has_cc"),
        "{out:?}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn an_aggregate_requires_its_own_subset_and_accepts_empty_declared_ingest() {
    let root = project("supply_aggregate", "toy.W.has_c");
    let model = "metamodel M { entity W { name: String } subset Special of W }";
    fs::write(root.join("pkg/demo/metamodel.siv"), model).unwrap();
    fs::write(
        root.join("pkg/demo/rules/r.siv"),
        r#"rule m.has_cc on M {
      summary "No special instances"
      docs "./r.md"
      invariant { assert count(w: Special) == 0 }
    }"#,
    )
    .unwrap();
    fs::write(
        root.join("siv/binder.siv"),
        "binder b { bind w: toy.W as M.W }",
    )
    .unwrap();
    let out = run(&root, Some("json"));
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let doc = json(&out);
    assert!(
        doc["message"].as_str().unwrap().contains("M.Special"),
        "{doc}"
    );
    assert!(doc.get("verdicts").is_none(), "{doc}");

    // A declared manual source can directly populate the canonical subset.
    // Its presence is sufficient without any rows in the ingest store.
    fs::create_dir(root.join("siv/ingest")).unwrap();
    fs::write(root.join("siv/ingest/manual.siv"), model).unwrap();
    let out = run(&root, Some("json"));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_reference_type_cannot_supply_or_emit_the_other_producers_entities() {
    let root = cross_file_project("reference_only");
    let manifest = root.join("ex/siv.extractor.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    let configure = |name: &str| {
        fs::write(
            &manifest,
            format!("{original}\nreference_types = ['{name}']\n"),
        )
        .unwrap()
    };
    configure("toy.Missing");
    assert!(
        json(&profiled_run(&root))["message"]
            .as_str()
            .unwrap()
            .contains("toy.Missing")
    );
    configure("toy.C");
    let missing = profiled_run(&root);
    assert_eq!(missing.status.code(), Some(3));
    assert!(
        json(&missing)["message"]
            .as_str()
            .unwrap()
            .contains("toy.C")
    );

    // The exact same canonical name from a second producer is now unambiguous.
    fs::create_dir_all(root.join("siv/ingest")).unwrap();
    fs::write(
        root.join("siv/ingest/manual.siv"),
        "metamodel toy { entity C { name: String } }",
    )
    .unwrap();
    let illegal = profiled_run(&root);
    assert_eq!(illegal.status.code(), Some(3));
    assert_eq!(json(&illegal)["phase"], "extraction");
    assert!(
        json(&illegal)["message"]
            .as_str()
            .unwrap()
            .contains("toy.C")
    );
    let path = root.join("data/b.txt");
    let ingest = Command::new(siv_bin())
        .arg("--project")
        .arg(&root)
        .arg("ingest")
        .arg(&path)
        .output()
        .unwrap();
    assert!(ingest.status.success(), "{ingest:?}");
    fs::remove_file(path).unwrap();
    for _ in 0..2 {
        let out = profiled_run(&root);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert_eq!(
            json(&out)["verdicts"][0]["findings"][0]["tuple"],
            serde_json::json!(["w1", "c1"])
        );
    }
    let _ = fs::remove_dir_all(root);
}
