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
        "[package]\nname = \"toy\"\nversion = \"0.1.0\"\nlicense = \"Apache-2.0\"\n\n[extractor]\ndependencies = []\nschema = \"schema.siv\"\ncache_scope = \"directory\"\nfile_patterns = [\"**/*.txt\"]\ncommand = [\"sh\", \"emit.sh\"]\n",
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
fn a_short_spelling_of_a_bound_relation_is_reported_in_human_json_and_sarif() {
    let root = project("short", "W.has_c");

    // The rule fails because the fact bound to nothing: that is the exit code, not the warning.
    let out = run(&root, None);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("[FAIL] m.has_cc"), "{stdout}");
    assert!(
        stdout.contains(
            "[UNBOUND RELATION] 'W.has_c' (1 fact(s), first at data/a.txt:7) reached no relation or `bind relation` source; did you mean 'toy.W.has_c'?"
        ),
        "{stdout}"
    );

    let doc = json(&run(&root, Some("json")));
    assert_eq!(
        doc["unbound_relations"],
        serde_json::json!([{
            "relation": "W.has_c",
            "facts": 1,
            "source_file": "data/a.txt",
            "line": 7,
            "suggestion": "toy.W.has_c"
        }])
    );

    let out = run(&root, Some("sarif"));
    assert_eq!(out.status.code(), Some(1));
    let notes: Vec<Value> = sarif_notifications(&json(&out))
        .into_iter()
        .filter(|n| n["properties"]["kind"] == "unbound_relation")
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0]["level"], "warning");
    assert_eq!(notes[0]["properties"]["relation"], "W.has_c");
    assert_eq!(notes[0]["properties"]["facts"], 1);
    assert!(
        notes[0]["message"]["text"]
            .as_str()
            .unwrap()
            .contains("did you mean 'toy.W.has_c'?")
    );
    let _ = fs::remove_dir_all(&root);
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
