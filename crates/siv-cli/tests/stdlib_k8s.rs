//! `stdlib/k8s` (`siv-extract-k8s`) through the real host: L2 certification of the package and a
//! consumer project whose rules read the extracted Kubernetes facts. The binary is resolved on
//! `PATH` exactly as a user's `siv.extractor.toml` `command` is.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn siv_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siv"))
}

fn k8s_package() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../stdlib/k8s")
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
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            fs::copy(e.path(), target).unwrap();
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("siv_stdlib_k8s_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn stdlib_k8s_package_is_l2_certified() {
    // Certification writes scratch data: run it on a copy, never inside the repository.
    let tmp = scratch("l2");
    let pkg = tmp.join("k8s");
    copy_dir(&k8s_package(), &pkg);
    let out = Command::new(siv_bin())
        .args(["test-l2", pkg.to_str().unwrap()])
        .env("PATH", path_with(&extractor_dir()))
        .output()
        .expect("failed to execute siv test-l2");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("L2 CERTIFIED"), "{stdout}");
    for size in ["small", "medium", "large", "labels"] {
        assert!(
            stdout.contains(&format!("[fixture PASS] {size}")),
            "{stdout}"
        );
    }
    let _ = fs::remove_dir_all(&tmp);
}

const METAMODEL: &str = "\
metamodel Infra {
  entity Workload {
    name: String
    namespace?: String
  }
  entity Ctr {
    name: String
    image_is_latest: Bool
    privileged: Bool
  }
  entity Lbl {
    key: String
    value: String
  }
  relation Workload.has_container(Ctr)
  relation Workload.has_label(Lbl)
}
";

const NO_LATEST: &str = "\
rule infra.no_latest_tag on Infra {
  summary \"Images must not float on latest\"
  docs \"./x.md\"
  invariant {
    for c: Ctr
    assert not (c.image_is_latest)
  }
}
";

const TEAM_LABEL: &str = "\
rule infra.team_label on Infra {
  summary \"Every workload carries a team label\"
  docs \"./x.md\"
  invariant {
    for w: Workload
    assert exists l: Lbl where (w.has_label(l) and l.key == \"team\")
  }
}
";

const BINDER: &str = "\
binder demo {
  bind workloads: k8s.Workload as Infra.Workload
  bind containers: k8s.Container as Infra.Ctr
  bind labels: k8s.Label as Infra.Lbl
  bind relation k8s.Workload.has_container as Infra.Workload.has_container
  bind relation k8s.Workload.has_label as Infra.Workload.has_label
}
";

fn consumer_project(name: &str) -> PathBuf {
    let root = scratch(name);
    copy_dir(
        &k8s_package().join("l2/fixtures/medium/input"),
        &root.join("k8s"),
    );
    let pkg = root.join("pkg/demo");
    fs::create_dir_all(pkg.join("rules")).unwrap();
    fs::write(pkg.join("metamodel.siv"), METAMODEL).unwrap();
    fs::write(pkg.join("rules/no_latest_tag.siv"), NO_LATEST).unwrap();
    fs::write(pkg.join("rules/team_label.siv"), TEAM_LABEL).unwrap();
    fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nlicense = \"Apache-2.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/no_latest_tag.siv\", \"rules/team_label.siv\"]\n",
    )
    .unwrap();
    let siv = root.join("siv");
    fs::create_dir_all(&siv).unwrap();
    fs::write(
        siv.join("deps.toml"),
        format!(
            "[rulesets]\ndemo = {{ path = \"../pkg/demo\" }}\n\n[extractors]\nk8s = {{ path = \"{}\" }}\n",
            k8s_package().display()
        ),
    )
    .unwrap();
    fs::write(
        siv.join("runtime.toml"),
        "[extractors.k8s]\ntargets = [\"k8s\"]\ntrusted = true\n",
    )
    .unwrap();
    fs::write(siv.join("binder.siv"), BINDER).unwrap();
    fs::write(
        siv.join("ruleset.siv"),
        "ruleset demo_rs {\n  use infra.no_latest_tag\n  use infra.team_label\n}\n",
    )
    .unwrap();
    root
}

fn run_siv(root: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(siv_bin())
        .args(["--project", root.to_str().unwrap()])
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

#[test]
fn rules_over_extracted_kubernetes_facts_bind_through_entities_and_relations() {
    let root = consumer_project("run");
    let (code, stdout, stderr) = run_siv(&root, &["run", "--static", "--invalidate-cache"]);
    // no_latest_tag fails on the `:latest` container (an entity binding); team_label passes
    // only if `k8s.Workload.has_label` was projected into `Infra.Workload.has_label`.
    assert_eq!(code, Some(1), "{stdout}\n{stderr}");
    assert!(stdout.contains("[FAIL] infra.no_latest_tag"), "{stdout}");
    assert!(
        stdout.contains("k8s/base/deploy.yaml:24")
            && stdout.contains("k8s:default/Deployment/api/container/api"),
        "{stdout}"
    );
    assert!(stdout.contains("[PASS] infra.team_label"), "{stdout}");

    let (code, stdout, stderr) = run_siv(&root, &["facts", "--stats"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("k8s.Workload: 1") && stdout.contains("k8s.Container: 2"),
        "{stdout}"
    );
    assert!(
        stdout.contains("k8s.Workload.has_label: 4"),
        "relations are stored under their qualified names: {stdout}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_extractor_error_fails_the_run_and_names_the_file_and_line() {
    let root = consumer_project("bad-input");
    fs::write(
        root.join("k8s/base/broken.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: a\n  name: b\n",
    )
    .unwrap();
    let (code, stdout, stderr) = run_siv(&root, &["run", "--static", "--no-cache"]);
    assert_ne!(code, Some(0), "{stdout}");
    assert!(
        stderr.contains("broken.yaml:5") && stderr.contains("duplicated key"),
        "{stderr}"
    );
    let _ = fs::remove_dir_all(&root);
}
