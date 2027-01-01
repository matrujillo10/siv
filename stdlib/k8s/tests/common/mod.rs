//! Test harness: writes manifests under a fresh directory, builds the payload v1 the host would
//! send, and runs the extractor either in-process (`run`) or as the real binary (`run_binary`).

#![allow(dead_code)]

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub facts: Vec<Value>,
}

pub struct Project {
    pub root: PathBuf,
}

pub fn project(name: &str) -> Project {
    let root =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("k8s-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    Project {
        root: root.canonicalize().unwrap(),
    }
}

impl Project {
    pub fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, content).unwrap();
        p
    }

    /// One payload target `scope_key` covering `files` (project-relative).
    pub fn target(&self, scope_key: &str, files: &[&str]) -> Value {
        let mut abs: Vec<String> = files
            .iter()
            .map(|f| self.root.join(f).to_string_lossy().into_owned())
            .collect();
        abs.sort();
        json!({"scope_key": scope_key, "path": self.root.to_string_lossy(), "files": abs})
    }

    pub fn payload(&self, targets: Vec<Value>, options: Value) -> String {
        json!({
            "project_root": self.root.to_string_lossy(),
            "cache_scope": "per_target",
            "options": options,
            "targets": targets,
        })
        .to_string()
    }
}

fn parse(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .map(|l| serde_json::from_str(l).expect("stdout is JSONL"))
        .collect()
}

pub fn run_payload(payload: &str) -> Out {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = siv_extractor_sdk::run_with(
        payload.as_bytes(),
        &mut out,
        &mut err,
        siv_extract_k8s::extract,
    );
    let stdout = String::from_utf8(out).unwrap();
    Out {
        code,
        facts: parse(&stdout),
        stdout,
        stderr: String::from_utf8(err).unwrap(),
    }
}

pub fn run_binary_payload(payload: &str) -> Out {
    let mut child = Command::new(env!("CARGO_BIN_EXE_siv-extract-k8s"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let o = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(o.stdout).unwrap();
    Out {
        code: o.status.code().unwrap(),
        facts: parse(&stdout),
        stdout,
        stderr: String::from_utf8(o.stderr).unwrap(),
    }
}

/// One file, one target `.`, default options.
pub fn run_one(name: &str, yaml: &str) -> Out {
    run_files(name, &[("m.yaml", yaml)], json!({}))
}

pub fn run_files(name: &str, files: &[(&str, &str)], options: Value) -> Out {
    let p = project(name);
    for (f, c) in files {
        p.write(f, c);
    }
    let names: Vec<&str> = files.iter().map(|(f, _)| *f).collect();
    run_payload(&p.payload(vec![p.target(".", &names)], options))
}

impl Out {
    pub fn ok(&self) -> &Self {
        assert_eq!(self.code, 0, "stderr: {}", self.stderr);
        assert_eq!(self.stderr, "");
        self
    }

    pub fn entity(&self, id: &str) -> &Value {
        self.facts
            .iter()
            .find(|f| f["kind"] == "entity" && f["id"] == id)
            .unwrap_or_else(|| panic!("no entity {id}; have {:?}", self.entity_ids()))
    }

    pub fn has_entity(&self, id: &str) -> bool {
        self.facts
            .iter()
            .any(|f| f["kind"] == "entity" && f["id"] == id)
    }

    pub fn entity_ids(&self) -> Vec<&str> {
        self.facts
            .iter()
            .filter(|f| f["kind"] == "entity")
            .map(|f| f["id"].as_str().unwrap())
            .collect()
    }

    pub fn attrs(&self, id: &str) -> &Value {
        &self.entity(id)["attrs"]
    }

    /// Targets of relation `name` leaving `from`, sorted.
    pub fn rel(&self, name: &str, from: &str) -> Vec<String> {
        let mut v: Vec<String> = self
            .facts
            .iter()
            .filter(|f| f["kind"] == "relation" && f["name"] == name && f["from"] == from)
            .flat_map(|f| {
                f["to"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t.as_str().unwrap().to_string())
            })
            .collect();
        v.sort();
        v
    }

    pub fn relations_named(&self, name: &str) -> usize {
        self.facts
            .iter()
            .filter(|f| f["kind"] == "relation" && f["name"] == name)
            .count()
    }

    pub fn fails_with(&self, needles: &[&str]) {
        assert_eq!(self.code, 1, "expected failure, stdout: {}", self.stdout);
        assert_eq!(
            self.stdout, "",
            "a failing run must write nothing to stdout"
        );
        for n in needles {
            assert!(
                self.stderr.contains(n),
                "stderr {:?} lacks {n:?}",
                self.stderr
            );
        }
        assert_eq!(
            self.stderr.lines().count(),
            1,
            "one error line: {}",
            self.stderr
        );
    }
}

pub const DEPLOY: &str = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
  namespace: shop
spec:
  replicas: 2
  selector: {matchLabels: {app: web}}
  template:
    metadata:
      labels: {app: web}
    spec:
      containers:
        - name: app
          image: example.com/web:1.0
";
