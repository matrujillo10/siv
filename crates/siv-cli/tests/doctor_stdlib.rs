//! `siv doctor` and the `siv-stdlib` extractors: detection from real files, whether the binaries
//! are on `PATH` (with their `--version`), and the snippets it prints.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn siv_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siv"))
}

/// Directory holding the three stdlib binaries next to `siv`; builds them when only `-p siv-cli`
/// was built.
fn extractor_dir() -> PathBuf {
    let dir = siv_bin().parent().unwrap().to_path_buf();
    let names = ["siv-extract-sql", "siv-extract-k8s", "siv-extract-scip"];
    if names.iter().any(|n| !dir.join(n).is_file()) {
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(["build", "--locked"])
            .args(names.iter().flat_map(|n| ["-p", n]))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("failed to run cargo build");
        assert!(status.success(), "cannot build the stdlib extractors");
    }
    dir
}

fn project(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("siv_doctor_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    for (path, body) in files {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }
    root
}

fn doctor(root: &Path, path_env: &std::ffi::OsStr, json: bool) -> (String, Value) {
    let mut cmd = Command::new(siv_bin());
    cmd.arg("--project").arg(root);
    if json {
        cmd.args(["--format", "json"]);
    }
    let out = cmd.arg("doctor").env("PATH", path_env).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let value = if json {
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
    } else {
        Value::Null
    };
    (text, value)
}

fn path_with(dir: &Path) -> std::ffi::OsString {
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).unwrap()
}

const WORKLOAD: &str = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n";

fn full_project(tag: &str) -> PathBuf {
    project(
        tag,
        &[
            ("db/migrations/001_init.sql", "create table a (id int);\n"),
            ("deploy/web.yaml", WORKLOAD),
            (
                "services/billing/pyproject.toml",
                "[project]\nname = \"billing\"\n",
            ),
            ("services/billing/app.py", "print(1)\n"),
            ("go.mod", "module example.com/x\n"),
            ("cmd/main.go", "package main\n"),
        ],
    )
}

#[test]
fn json_recommends_the_stdlib_extractors_for_the_files_found_with_install_state() {
    let root = full_project("json");
    // With the binaries on PATH: installed, with the version they report.
    let (_, doc) = doctor(&root, &path_with(&extractor_dir()), true);
    let recs = doc["stdlib_recommendations"].as_array().unwrap();
    let by: std::collections::BTreeMap<&str, &Value> = recs
        .iter()
        .map(|r| (r["extractor"].as_str().unwrap(), r))
        .collect();
    assert_eq!(
        by.keys().copied().collect::<Vec<_>>(),
        ["siv-extract-k8s", "siv-extract-scip", "siv-extract-sql"]
    );
    let version = format!("{} {}", "siv-extract-sql", env!("CARGO_PKG_VERSION"));
    let sql = by["siv-extract-sql"];
    assert_eq!(sql["binary"]["installed"], true);
    assert_eq!(sql["binary"]["version"], version);
    assert_eq!(sql["targets"], serde_json::json!(["db/migrations"]));
    assert_eq!(sql["starter_ruleset"]["package"], "siv-stdlib-data");
    assert_eq!(sql["starter_ruleset"]["path"], "stdlib/rulesets/data");
    assert_eq!(sql["trusted_required"], true);
    assert_eq!(
        by["siv-extract-k8s"]["targets"],
        serde_json::json!(["deploy"])
    );
    assert_eq!(
        by["siv-extract-k8s"]["starter_ruleset"]["package"],
        "siv-stdlib-infra"
    );
    let scip = by["siv-extract-scip"];
    assert_eq!(scip["starter_ruleset"]["package"], "siv-stdlib-code");
    // The root go.mod makes `.` the single target; each language root gets its indexer command.
    assert_eq!(scip["targets"], serde_json::json!(["."]));
    let cmds: Vec<&str> = scip["indexers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["ci_command"].as_str().unwrap())
        .collect();
    assert!(cmds.contains(&"scip-go --output index.scip"), "{cmds:?}");
    assert!(
        cmds.contains(&"(cd services/billing && scip-python index . --project-name billing --output index.scip)"),
        "{cmds:?}"
    );
    assert_eq!(doc["scan"]["truncated"], false);

    // The snippets are the manifests siv loads.
    let deps = sql["deps_toml"].as_str().unwrap();
    assert!(deps.contains("siv-extract-sql = { git = \""), "{deps}");
    assert!(deps.contains("subdir = \"stdlib/sql\""), "{deps}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_binary_missing_from_path_is_reported_missing_with_the_install_commands() {
    let root = full_project("missing");
    // A PATH without the stdlib binaries (and without cargo's bin dir).
    let (human, doc) = doctor(&root, std::ffi::OsStr::new("/usr/bin:/bin"), true);
    for r in doc["stdlib_recommendations"].as_array().unwrap() {
        assert_eq!(r["binary"]["installed"], false, "{r}");
        assert!(r["binary"]["version"].is_null());
        let install: Vec<&str> = r["install"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap())
            .collect();
        assert!(
            install[0].starts_with("cargo install --path <siv-repo>/stdlib/"),
            "{install:?}"
        );
        assert!(
            install[1].starts_with("cargo install --git https://"),
            "{install:?}"
        );
    }
    assert!(
        doc["recommended_missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m
                .as_str()
                .unwrap()
                .starts_with("siv-extract-sql (siv-stdlib data): cargo install --git")),
        "{human}"
    );
    let (human, _) = doctor(&root, std::ffi::OsStr::new("/usr/bin:/bin"), false);
    assert!(
        human.contains("siv-stdlib extractors for what was found:"),
        "{human}"
    );
    assert!(
        !human.contains("ask user approval before installing"),
        "{human}"
    );
    assert!(human.contains("-> siv-extract-sql  [MISSING]"), "{human}");
    assert!(
        human.contains("cargo install --path <siv-repo>/stdlib/sql"),
        "{human}"
    );
    assert!(
        human.contains(
            "starter ruleset: siv-stdlib-data (stdlib/rulesets/data in the siv repository)"
        ),
        "{human}"
    );
    assert!(human.contains("targets = [\"db/migrations\"]"), "{human}");
    assert!(
        human.contains("in CI: scip-go --output index.scip"),
        "{human}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_repository_without_those_files_gets_no_recommendation() {
    let root = project(
        "none",
        &[("README.md", "hi\n"), ("src/main.rs", "fn main() {}\n")],
    );
    let (human, doc) = doctor(&root, &path_with(&extractor_dir()), true);
    assert_eq!(doc["stdlib_recommendations"], serde_json::json!([]));
    let (human_text, _) = doctor(&root, &path_with(&extractor_dir()), false);
    assert!(
        human_text
            .contains("no SQL files, Kubernetes manifests or Python/TypeScript/Go projects found"),
        "{human_text}"
    );
    let _ = (human, fs::remove_dir_all(&root));
}

#[test]
fn the_scan_is_bounded_and_says_when_it_stopped() {
    // More entries than the cap: the walk stops, deterministically, and reports it.
    let mut files: Vec<(String, &str)> = (0..20_100)
        .map(|i| (format!("big/f{i:05}.txt"), ""))
        .collect();
    files.push(("zzz/late.sql".to_string(), "select 1;"));
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, b)| (p.as_str(), *b)).collect();
    let root = project("big", &refs);
    let started = std::time::Instant::now();
    let (human, doc) = doctor(&root, std::ffi::OsStr::new("/usr/bin:/bin"), true);
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    assert_eq!(doc["scan"]["truncated"], true);
    assert_eq!(doc["scan"]["entries_visited"], doc["scan"]["entry_limit"]);
    // `zzz/late.sql` sorts after the cap: not found, and the report says why it may be missing.
    assert_eq!(doc["stdlib_recommendations"], serde_json::json!([]));
    let (human_text, _) = doctor(&root, std::ffi::OsStr::new("/usr/bin:/bin"), false);
    assert!(human_text.contains("STOPPED AT THE LIMIT"), "{human_text}");
    let _ = (human, fs::remove_dir_all(&root));
}
