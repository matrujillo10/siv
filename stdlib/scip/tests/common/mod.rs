//! Shared helpers: run the real binary on a directory of indexes, parse its Fact IR, copy
//! fixtures, and build synthetic indexes for the cases no real indexer produces.
#![allow(dead_code)]

use protobuf::{EnumOrUnknown, Message};
use scip::types::{Document, Index, Metadata, Occurrence, ToolInfo};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

pub fn fixture(size: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("l2/fixtures")
        .join(size)
        .join("input")
}

/// A fresh scratch directory, removed on drop.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "siv-scip-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

pub fn scip_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "scip") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Runs the extractor on `target` (one scope, a directory under `project`), listing every
/// `.scip` below it exactly as the host does.
pub fn run_target(project: &Path, target: &Path, options: Value) -> Outcome {
    let files: Vec<String> = scip_files(target)
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let scope_key = target
        .strip_prefix(project)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let payload = json!({
        "project_root": project.to_string_lossy(),
        "cache_scope": "per_target",
        "options": options,
        "targets": [{
            "scope_key": if scope_key.is_empty() { ".".to_string() } else { scope_key },
            "path": target.to_string_lossy(),
            "files": files,
        }],
    });
    run_payload(&payload.to_string())
}

pub fn run_payload(payload: &str) -> Outcome {
    let mut child = Command::new(env!("CARGO_BIN_EXE_siv-extract-scip"))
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
    let out = child.wait_with_output().unwrap();
    Outcome {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

pub fn run(dir: &Path, options: Value) -> Outcome {
    run_target(dir, dir, options)
}

/// Runs on a fixture and asserts success.
pub fn facts_of(dir: &Path, options: Value) -> Facts {
    let o = run(dir, options);
    assert_eq!((o.code, o.stderr.as_str()), (0, ""), "{}", o.stderr);
    Facts::parse(&o.stdout)
}

#[derive(Debug)]
pub struct Entity {
    pub etype: String,
    pub attrs: BTreeMap<String, Value>,
    pub file: String,
    pub line: u64,
}

#[derive(Debug, Default)]
pub struct Facts {
    pub entities: BTreeMap<String, Entity>,
    /// `(relation, from, to) -> (source_file, line)`
    pub relations: BTreeMap<(String, String, String), (String, u64)>,
}

impl Facts {
    pub fn parse(stdout: &str) -> Facts {
        let mut f = Facts::default();
        for line in stdout.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            match v["kind"].as_str().unwrap() {
                "header" => {}
                "entity" => {
                    f.entities.insert(
                        v["id"].as_str().unwrap().to_string(),
                        Entity {
                            etype: v["type"].as_str().unwrap().to_string(),
                            attrs: v["attrs"]
                                .as_object()
                                .unwrap()
                                .iter()
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect(),
                            file: v["source_file"].as_str().unwrap().to_string(),
                            line: v["line"].as_u64().unwrap(),
                        },
                    );
                }
                "relation" => {
                    for to in v["to"].as_array().unwrap() {
                        f.relations.insert(
                            (
                                v["name"].as_str().unwrap().to_string(),
                                v["from"].as_str().unwrap().to_string(),
                                to.as_str().unwrap().to_string(),
                            ),
                            (
                                v["source_file"].as_str().unwrap().to_string(),
                                v["line"].as_u64().unwrap(),
                            ),
                        );
                    }
                }
                other => panic!("unexpected record {other}"),
            }
        }
        f
    }

    pub fn has(&self, rel: &str, from: &str, to: &str) -> bool {
        self.relations
            .contains_key(&(rel.to_string(), from.to_string(), to.to_string()))
    }

    /// Asserts the edge exists, with a readable failure.
    pub fn assert_rel(&self, rel: &str, from: &str, to: &str) {
        assert!(
            self.has(rel, from, to),
            "missing {rel}: {from} -> {to}\nhave {rel}:\n{}",
            self.relations
                .keys()
                .filter(|(r, _, _)| r == rel)
                .map(|(_, f, t)| format!("  {f} -> {t}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    pub fn assert_no_rel(&self, rel: &str, from: &str, to: &str) {
        assert!(!self.has(rel, from, to), "unexpected {rel}: {from} -> {to}");
    }

    pub fn entity(&self, id: &str) -> &Entity {
        self.entities
            .get(id)
            .unwrap_or_else(|| panic!("no entity {id}"))
    }

    pub fn ids_of(&self, etype: &str) -> BTreeSet<&str> {
        self.entities
            .iter()
            .filter(|(_, e)| e.etype == etype)
            .map(|(id, _)| id.as_str())
            .collect()
    }

    pub fn rels(&self, rel: &str) -> usize {
        self.relations.keys().filter(|(r, _, _)| r == rel).count()
    }
}

// ── synthetic indexes ──────────────────────────────────────────────────────

pub const PROJECT_ROOT_FILE_URI: &str = "file:///ci/runner/work/repo";

pub fn metadata(root: &str) -> Metadata {
    let mut m = Metadata::new();
    m.project_root = root.to_string();
    let mut t = ToolInfo::new();
    t.name = "scip-python".to_string();
    t.version = "0.0.0".to_string();
    m.tool_info = Some(t).into();
    m
}

pub fn occurrence(symbol: &str, range: &[i32], roles: i32, enclosing: &[i32]) -> Occurrence {
    let mut o = Occurrence::new();
    o.symbol = symbol.to_string();
    o.range = range.to_vec();
    o.symbol_roles = roles;
    o.enclosing_range = enclosing.to_vec();
    o
}

pub fn document(path: &str, occurrences: Vec<Occurrence>) -> Document {
    let mut d = Document::new();
    d.relative_path = path.to_string();
    d.occurrences = occurrences;
    d
}

pub fn index(root: &str, docs: Vec<Document>) -> Index {
    let mut i = Index::new();
    i.metadata = Some(metadata(root)).into();
    i.documents = docs;
    i
}

pub fn write_index(path: &Path, idx: &Index) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, idx.write_to_bytes().unwrap()).unwrap();
}

pub fn unknown_enum<E: protobuf::Enum>(n: i32) -> EnumOrUnknown<E> {
    EnumOrUnknown::from_i32(n)
}

pub const DEF: i32 = 1;
pub const IMPORT: i32 = 2;
pub const READ: i32 = 8;
