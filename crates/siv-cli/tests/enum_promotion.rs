//! `siv run` end to end on an entity typed by an explicit entity binding: the declarative Back-end and an
//! external formal Back-end (a real subprocess) see enum attributes in one spelling, and a value
//! that an enum type and a `String` type read differently is an `ERROR`, never a green run.

use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// Reports every entity whose `a` and `b` are the same text, as a Back-end author would write it.
const CHECK_PY: &str = r#"import json, sys

bad = [e["id"] for e in json.load(sys.stdin)["entities"] if "M.Item" in e["types"] and e["attrs"]["a"] == e["attrs"]["b"]]
for i in bad:
    print(json.dumps({"kind": "finding", "entity_id": i, "message": "a equals b"}))
print(json.dumps({"kind": "done", "status": "fail" if bad else "pass"}))
"#;

/// Runs `for i: Item assert i.a != i.b` over one `raw.Item` fact.
fn run(tag: &str, binder: &str, a: &str, b: &str) -> (Option<i32>, Value) {
    let root = std::env::temp_dir().join(format!("siv_enum_promo_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let write = |path: &str, text: &str| {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    };
    write(
        "pkg/siv.ruleset.toml",
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/differ.siv\"]\n",
    );
    write(
        "pkg/metamodel.siv",
        "metamodel M {\n  enum Status { Pending, Done }\n  entity Root { name: String }\n  entity Item { a: Status  b: Status }\n  entity Rec { a: String }\n  relation Root.owns(Item)\n  relation Root.logs(Rec)\n}\n",
    );
    write(
        "pkg/rules/differ.siv",
        "rule t.differ on M {\n  summary \"a and b differ\"\n  docs \"d.md\"\n  invariant {\n    for i: Item\n    assert i.a != i.b\n  }\n}\nopaque rule t.external on M { summary \"same check\" docs \"d\" reason \"external\" }\n",
    );
    write(
        "pkg/backends/cmp/backend.toml",
        "id = \"cmp\"\nrule = \"t.external\"\nkind = \"formal\"\nregime = \"exact_static\"\ncommand = [\"python3\", \"check.py\"]\ntimeout_ms = 10000\n",
    );
    write("pkg/backends/cmp/check.py", CHECK_PY);
    write(
        "app/siv/deps.toml",
        "[rulesets]\nt = { path = \"../../pkg\" }\n",
    );
    write(
        "app/siv/runtime.toml",
        "[backends.\"t/cmp\"]\ntrusted = true\n",
    );
    write(
        "app/siv/ruleset.siv",
        "ruleset r {\n  use t.differ use t.external\n}\n",
    );
    write(
        "app/siv/binder.siv",
        &format!("binder app {{\n  bind roots: raw.Root as M.Root\n  {binder}\n}}\n"),
    );
    write(
        "app/siv/ingest/manual.siv",
        "metamodel raw { entity Root { name: String } entity Item { a: String b: String } relation Root.owns(Item) relation Root.logs(Item) }",
    );
    let facts = [
        serde_json::json!({"kind": "entity", "id": "r", "type": "raw.Root", "attrs": {"name": "r"}, "source_file": "f", "line": 1}),
        serde_json::json!({"kind": "entity", "id": "i", "type": "raw.Item", "attrs": {"a": a, "b": b}, "source_file": "f", "line": 2}),
        serde_json::json!({"kind": "relation", "name": "raw.Root.owns", "from": "r", "to": "i", "source_file": "f", "line": 3}),
        serde_json::json!({"kind": "relation", "name": "raw.Root.logs", "from": "r", "to": "i", "source_file": "f", "line": 4}),
    ];
    write("facts.jsonl", &facts.map(|f| f.to_string() + "\n").concat());

    let siv = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_siv"))
            .arg("--project")
            .arg(root.join("app"))
            .args(args)
            .output()
            .unwrap()
    };
    let facts_path: PathBuf = root.join("facts.jsonl");
    let ingest = siv(&["ingest", facts_path.to_str().unwrap()]);
    assert!(ingest.status.success(), "{tag}: {ingest:?}");
    let out = siv(&["run", "--static", "--format", "json"]);
    let report = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let _ = fs::remove_dir_all(&root);
    (out.status.code(), report)
}

#[test]
fn enum_spellings_of_bound_entities_cannot_turn_a_run_green() {
    let owns = "bind items: raw.Item as M.Item\n  bind relation raw.Root.owns as M.Root.owns";
    let bound = "bind items: raw.Item as M.Item";
    let owns_and_logs = format!(
        "{owns}\n  bind recs: raw.Item where true as M.Rec\n  bind relation raw.Root.logs as M.Root.logs"
    );

    // (tag, binder, a, b, exit code, status of both rules and each implementation)
    for (tag, binder, a, b, exit, status) in [
        ("bound", bound, "Status.Pending", "Pending", 1, "FAIL"),
        ("bound_edge", owns, "Status.Pending", "Pending", 1, "FAIL"),
        (
            "bound_edge_full",
            owns,
            "M.Status.Pending",
            "Pending",
            1,
            "FAIL",
        ),
        ("bound_edge_same", owns, "Pending", "Pending", 1, "FAIL"),
        (
            "bound_edge_other",
            owns,
            "Status.Pending",
            "Done",
            0,
            "PASS",
        ),
        (
            "views_agree",
            owns_and_logs.as_str(),
            "Pending",
            "Status.Pending",
            1,
            "FAIL",
        ),
    ] {
        let (code, report) = run(tag, binder, a, b);
        let verdicts = report["verdicts"].as_array().unwrap();
        assert_eq!(verdicts.len(), 2, "{report}");
        let verdict = verdicts.iter().find(|v| v["rule"] == "t.differ").unwrap();
        assert_eq!(code, Some(exit), "{tag}: {report}");
        assert_eq!(verdict["status"], status, "{tag}: {report}");
        assert_eq!(verdict["entities_evaluated"], 1, "{tag}: {report}");
        assert_eq!(verdict["disagreements"], serde_json::json!([]), "{tag}");
        for v in verdicts {
            let backends = v["backends"].as_array().unwrap();
            assert_eq!(backends.len(), 1, "{tag}: {report}");
            assert_eq!(backends[0]["status"], status, "{tag}: {report}");
        }
    }

    let (code, report) = run("views_differ", &owns_and_logs, "Status.Pending", "Pending");
    assert_eq!(code, Some(3), "{report}");
    let verdict = &report["verdicts"][0];
    assert_eq!(verdict["status"], "ERROR", "{report}");
    assert_eq!(verdict["errors"][0]["kind"], "data_quality", "{report}");
    let detail = verdict["errors"][0]["stderr_excerpt"].as_str().unwrap();
    for part in ["M.Item.a", "M.Rec.a", "'i' (f:2)", "Status.Pending"] {
        assert!(detail.contains(part), "missing `{part}`: {detail}");
    }
}

#[test]
fn an_untyped_endpoint_aborts_before_dispatching_either_backend() {
    let (code, report) = run(
        "untyped",
        "bind items: raw.Item where false as M.Item\n  bind relation raw.Root.owns as M.Root.owns",
        "Pending",
        "Done",
    );
    assert_eq!(code, Some(3), "{report}");
    assert_eq!(report["status"], "aborted");
    assert_eq!(report["phase"], "binding");
    assert!(report.get("verdicts").is_none());
    assert!(
        report["message"]
            .as_str()
            .unwrap()
            .contains("to 'i' expected M.Item")
    );
}
