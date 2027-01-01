//! `siv doctor` and the `siv-stdlib` extractors: detection from real files, whether the binaries
//! are next to the host (with their `--version`), and the snippets it prints.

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
    let suffix = std::env::consts::EXE_SUFFIX;
    let missing = |name: &&str| !dir.join(format!("{name}{suffix}")).is_file();
    if names.iter().any(missing) {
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

// These fixtures only need a different installation path. Avoid opening the
// executable for writing while other tests spawn children. On Linux a child
// can briefly inherit the writer across fork and cause ETXTBSY at exec.
fn install_binary(source: &Path, destination: &Path) {
    if fs::hard_link(source, destination).is_err() {
        // The temporary directory may live on a different filesystem.
        fs::copy(source, destination).unwrap();
    }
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
    doctor_at(&siv_bin(), root, path_env, json)
}

fn doctor_at(bin: &Path, root: &Path, path_env: &std::ffi::OsStr, json: bool) -> (String, Value) {
    let mut cmd = Command::new(bin);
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
    // The physical siblings are available even with no companions on PATH.
    let dir = extractor_dir().canonicalize().unwrap();
    let (_, doc) = doctor(&root, root.as_os_str(), true);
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
    for (name, rec) in &by {
        let expected = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(rec["binary"]["path"], expected.to_str().unwrap());
        assert_eq!(rec["binary"]["installed"], true);
        assert!(rec["binary"]["warning"].is_null());
    }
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

    // Every source fallback must pin the reviewed, per_target-compatible metadata.
    for (name, subdir) in [
        ("siv-extract-sql", "stdlib/sql"),
        ("siv-extract-scip", "stdlib/scip"),
        ("siv-extract-k8s", "stdlib/k8s"),
    ] {
        let deps = by[name]["deps_toml"].as_str().unwrap();
        let snippet: toml::Value = toml::from_str(deps).unwrap();
        let source = &snippet["extractors"][name];
        assert_eq!(source["git"].as_str(), Some(env!("CARGO_PKG_REPOSITORY")));
        assert_eq!(source["subdir"].as_str(), Some(subdir));
        assert_eq!(
            source["rev"].as_str(),
            Some("17d42d7805ea604e715dcceae3e671fc2adc6602")
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn missing_companions_are_reported_even_when_path_has_them() {
    let root = full_project("missing");
    let bin = root.with_file_name(format!("siv isolated cli {}", std::process::id()));
    fs::create_dir(&bin).unwrap();
    let cli = bin.join(siv_bin().file_name().unwrap());
    install_binary(&siv_bin(), &cli);
    let path = path_with(&extractor_dir());
    let (human, doc) = doctor_at(&cli, &root, &path, true);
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
            install[0].contains("same revision and profile beside siv"),
            "{install:?}"
        );
        assert!(
            install[1].contains("verified SIV bundle")
                && !install.iter().any(|i| i.contains("--git")),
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
                .starts_with("siv-extract-sql (siv-stdlib data): Build siv-extract-sql")),
        "{human}"
    );
    let (human, _) = doctor_at(&cli, &root, &path, false);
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
        human.contains("Build siv-extract-sql from the same revision and profile beside siv."),
        "{human}"
    );
    assert!(
        human.contains("starter ruleset: siv-stdlib-data (stdlib/rulesets/data)"),
        "{human}"
    );
    assert!(human.contains("targets = [\"db/migrations\"]"), "{human}");
    assert!(
        human.contains("in CI: scip-go --output index.scip"),
        "{human}"
    );
    fs::remove_dir_all(bin).unwrap();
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

#[cfg(unix)]
#[test]
fn doctor_follows_the_cli_link_but_never_probes_a_redirected_companion() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = project("links", &[("db/schema.sql", "select 1;")]);
    let prefix = root.join("Cellar A/libexec");
    let bin = prefix.join("bin");
    let other = root.join("other bin");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir(&other).unwrap();
    for marker in ["BUILD.txt", "FILES.sha256"] {
        fs::write(prefix.join(marker), "").unwrap();
    }
    install_binary(&siv_bin(), &bin.join("siv"));
    let cli = other.join("siv");
    symlink(bin.join("siv"), &cli).unwrap();
    let name = "siv-extract-sql";
    let trap = other.join(name);
    let sentinel = root.join("probed");
    fs::write(&trap, "#!/bin/sh\n: > \"$SIV_PROBE_MARKER\"\n").unwrap();
    fs::set_permissions(&trap, fs::Permissions::from_mode(0o755)).unwrap();
    let probe = || {
        let out = Command::new(&cli)
            .arg("--project")
            .arg(&root)
            .args(["--format", "json", "doctor"])
            .env("SIV_PROBE_MARKER", &sentinel)
            .env("PATH", &other)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(!sentinel.exists());
        doc["stdlib_recommendations"][0].clone()
    };
    let sibling = bin.join(name);
    symlink(&trap, &sibling).unwrap();
    let bad = probe();
    assert_eq!(bad["binary"]["installed"], false);
    assert!(bad["binary"]["warning"].is_string());
    fs::remove_file(&sibling).unwrap();
    install_binary(&extractor_dir().join(name), &sibling);
    let good = probe();
    assert_eq!(good["binary"]["installed"], true);
    assert_eq!(
        good["binary"]["path"],
        sibling.canonicalize().unwrap().to_str().unwrap()
    );
    assert!(
        good["deps_toml"]
            .as_str()
            .unwrap()
            .contains("Cellar A/libexec/share/siv/stdlib/sql")
    );
    fs::remove_dir_all(root).unwrap();
}
