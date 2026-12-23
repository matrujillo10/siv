//! The bounded repository scan behind `siv doctor`'s surface detection.
//!
//! `siv doctor` used to look at a handful of fixed paths in the project root. Recommending
//! `siv-stdlib` extractors needs real files (SQL migration directories, Kubernetes manifests,
//! language manifests *and* sources, wherever they are in a monorepo), so this module walks the
//! project once. The walk is bounded so it stays fast on big repositories:
//!
//! * at most [`MAX_ENTRIES`] files and directories are visited, in sorted (deterministic) order;
//!   when the cap is hit the scan stops and says so (`truncated`), because what it found is then a
//!   lower bound, never silently the whole picture;
//! * at most [`MAX_DEPTH`] directory levels below the root;
//! * `.gitignore` files are honoured (also outside a git work tree) while global git excludes are
//!   not, so the result does not depend on the developer's machine; dot-files and dot-directories
//!   are skipped, and so are well-known dependency and build directories ([`SKIPPED_DIRS`]);
//! * at most [`MAX_YAML_SNIFFED`] YAML files are opened, and only their first [`SNIFF_BYTES`] bytes.
//!
//! Nothing is parsed: a YAML file counts as a Kubernetes manifest when its head has top-level
//! `apiVersion:` and `kind:` keys and no template action (`{{`). That is detection, not
//! extraction; `siv-extract-k8s` parses the real YAML with a real parser.

use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

/// Files plus directories visited before the scan stops.
pub const MAX_ENTRIES: usize = 20_000;
/// Directory levels below the project root that are entered.
pub const MAX_DEPTH: usize = 12;
/// YAML files whose head is read.
pub const MAX_YAML_SNIFFED: usize = 500;
/// Bytes read from the start of each sniffed YAML file.
pub const SNIFF_BYTES: usize = 8 * 1024;

/// Directory names never entered (dependency and build output); dot-directories are skipped too.
pub const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "vendor",
    "dist",
    "build",
    "__pycache__",
    "site-packages",
    "venv",
];

/// What the scan did, reported next to its findings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ScanSummary {
    pub entries_visited: usize,
    pub entry_limit: usize,
    /// The entry cap stopped the walk: the findings are a lower bound.
    pub truncated: bool,
    pub yaml_files_inspected: usize,
    /// More YAML files than [`MAX_YAML_SNIFFED`] exist: manifests among the rest are not counted.
    pub yaml_inspection_truncated: bool,
}

/// A language the `siv-extract-scip` indexers cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeLang {
    Python,
    TypeScript,
    JavaScript,
    Go,
}

/// Everything the doctor needs from one walk. Directories are project-relative, `/`-separated,
/// `.` for the root.
#[derive(Debug, Clone, Default)]
pub struct Scan {
    pub summary: ScanSummary,
    /// Directory -> number of `.sql` files directly in it.
    pub sql_dirs: BTreeMap<String, usize>,
    /// Directory -> number of Kubernetes manifest files directly in it.
    pub k8s_dirs: BTreeMap<String, usize>,
    /// YAML files with `apiVersion`/`kind` that contain a template action (Helm charts).
    pub templated_manifests: usize,
    /// `kustomization.yaml` files (their overlays repeat object IDs, a documented blind spot).
    pub kustomizations: usize,
    /// Directory -> languages whose manifest (`pyproject.toml`, `go.mod`, ...) sits there.
    pub manifests: BTreeMap<String, BTreeSet<CodeLang>>,
    /// Language -> directories that directly hold at least one source file of it.
    pub sources: BTreeMap<CodeLang, BTreeSet<String>>,
    /// Directories holding a `tsconfig.json`.
    pub tsconfig_dirs: BTreeSet<String>,
    /// Directories holding an Alembic `env.py`-style migration set (Python migrations, not SQL).
    pub alembic_dirs: BTreeSet<String>,
}

/// Walks `root` under the bounds in the module docs.
pub fn scan_project(root: &Path) -> Scan {
    scan_project_with(root, MAX_ENTRIES)
}

/// [`scan_project`] with an explicit entry cap (tests).
pub fn scan_project_with(root: &Path, max_entries: usize) -> Scan {
    let mut scan = Scan {
        summary: ScanSummary {
            entry_limit: max_entries,
            ..Default::default()
        },
        ..Default::default()
    };
    let walker = ignore::WalkBuilder::new(root)
        .standard_filters(false)
        .hidden(true)
        .git_ignore(true)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .max_depth(Some(MAX_DEPTH))
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|entry| {
            !(entry.file_type().is_some_and(|t| t.is_dir())
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| SKIPPED_DIRS.contains(&n)))
        })
        .build();
    for entry in walker {
        let Ok(entry) = entry else { continue };
        if entry.depth() == 0 {
            continue;
        }
        if scan.summary.entries_visited >= max_entries {
            scan.summary.truncated = true;
            break;
        }
        scan.summary.entries_visited += 1;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel_dir = entry
            .path()
            .parent()
            .and_then(|p| p.strip_prefix(root).ok())
            .map(rel_string)
            .unwrap_or_else(|| ".".into());
        let name = entry.file_name().to_string_lossy().into_owned();
        scan.record_file(&rel_dir, &name, entry.path());
    }
    scan
}

fn rel_string(p: &Path) -> String {
    let s = p
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if s.is_empty() { ".".into() } else { s }
}

impl Scan {
    fn record_file(&mut self, dir: &str, name: &str, path: &Path) {
        match name {
            "pyproject.toml" | "setup.py" | "setup.cfg" | "requirements.txt" | "Pipfile" => {
                self.manifests
                    .entry(dir.to_string())
                    .or_default()
                    .insert(CodeLang::Python);
            }
            "go.mod" => {
                self.manifests
                    .entry(dir.to_string())
                    .or_default()
                    .insert(CodeLang::Go);
            }
            "package.json" => {
                self.manifests
                    .entry(dir.to_string())
                    .or_default()
                    .insert(CodeLang::JavaScript);
            }
            "tsconfig.json" => {
                self.tsconfig_dirs.insert(dir.to_string());
                self.manifests
                    .entry(dir.to_string())
                    .or_default()
                    .insert(CodeLang::TypeScript);
            }
            "alembic.ini" => {
                self.alembic_dirs.insert(dir.to_string());
            }
            _ => {}
        }
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        let source = |scan: &mut Scan, lang| {
            scan.sources
                .entry(lang)
                .or_default()
                .insert(dir.to_string());
        };
        match ext.as_str() {
            "sql" => *self.sql_dirs.entry(dir.to_string()).or_insert(0) += 1,
            "py" => source(self, CodeLang::Python),
            "ts" | "tsx" | "mts" | "cts" => source(self, CodeLang::TypeScript),
            "js" | "jsx" | "mjs" | "cjs" => source(self, CodeLang::JavaScript),
            "go" => source(self, CodeLang::Go),
            "yaml" | "yml" => self.sniff_yaml(dir, path),
            _ => {}
        }
    }

    fn sniff_yaml(&mut self, dir: &str, path: &Path) {
        if self.summary.yaml_files_inspected >= MAX_YAML_SNIFFED {
            self.summary.yaml_inspection_truncated = true;
            return;
        }
        self.summary.yaml_files_inspected += 1;
        let Some(head) = read_head(path) else { return };
        match classify_yaml_head(&head) {
            YamlKind::Manifest => *self.k8s_dirs.entry(dir.to_string()).or_insert(0) += 1,
            YamlKind::Templated => self.templated_manifests += 1,
            YamlKind::Kustomization => self.kustomizations += 1,
            YamlKind::Other => {}
        }
    }
}

fn read_head(path: &Path) -> Option<String> {
    let mut buf = vec![0u8; SNIFF_BYTES];
    let mut file = std::fs::File::open(path).ok()?;
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    buf.truncate(filled);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum YamlKind {
    /// Top-level `apiVersion` and `kind`, no template action.
    Manifest,
    /// Top-level `apiVersion` and `kind` but containing `{{` (a Helm template).
    Templated,
    /// `kind: Kustomization`: skipped by `siv-extract-k8s`.
    Kustomization,
    Other,
}

/// Classifies the head of a YAML file; see the module docs for what this does not claim.
pub(super) fn classify_yaml_head(head: &str) -> YamlKind {
    let has_template = head.contains("{{");
    let mut api_version = false;
    let mut kind: Option<&str> = None;
    let mut saw_manifest = false;
    let mut saw_templated = false;
    let mut saw_kustomization = false;
    let flush = |api_version: &mut bool,
                 kind: &mut Option<&str>,
                 saw_manifest: &mut bool,
                 saw_templated: &mut bool,
                 saw_kustomization: &mut bool| {
        match (*api_version, *kind) {
            (true, Some("Kustomization")) => *saw_kustomization = true,
            (true, Some(_)) if has_template => *saw_templated = true,
            (true, Some(_)) => *saw_manifest = true,
            _ => {}
        }
        *api_version = false;
        *kind = None;
    };
    for line in head.lines() {
        let trimmed = line.trim_end();
        if trimmed == "---" || trimmed == "..." {
            flush(
                &mut api_version,
                &mut kind,
                &mut saw_manifest,
                &mut saw_templated,
                &mut saw_kustomization,
            );
            continue;
        }
        if line.starts_with("apiVersion:") {
            api_version = true;
        } else if let Some(rest) = line.strip_prefix("kind:") {
            kind.get_or_insert(rest.trim().trim_matches(['"', '\'']));
        }
    }
    flush(
        &mut api_version,
        &mut kind,
        &mut saw_manifest,
        &mut saw_templated,
        &mut saw_kustomization,
    );
    if saw_templated {
        YamlKind::Templated
    } else if saw_manifest {
        YamlKind::Manifest
    } else if saw_kustomization {
        YamlKind::Kustomization
    } else {
        YamlKind::Other
    }
}

/// The topmost directories of `dirs`: any directory with an ancestor in the set is dropped, so
/// no two results overlap (extractor targets must not, or a fact would belong to two scopes).
pub fn topmost_dirs<'a>(dirs: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let set: BTreeSet<&str> = dirs.into_iter().map(String::as_str).collect();
    set.iter()
        .filter(|d| !set.iter().any(|other| is_ancestor(other, d)))
        .map(|d| d.to_string())
        .collect()
}

/// Whether `ancestor` is a proper ancestor directory of `dir` (`.` is of everything).
pub fn is_ancestor(ancestor: &str, dir: &str) -> bool {
    ancestor != dir && (ancestor == "." || dir.starts_with(&format!("{ancestor}/")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tree(tag: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("siv_scan_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (path, body) in files {
            let p = root.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        }
        root
    }

    #[test]
    fn yaml_heads_are_classified_by_top_level_keys_only() {
        let k = classify_yaml_head;
        assert_eq!(
            k("apiVersion: apps/v1\nkind: Deployment\n"),
            YamlKind::Manifest
        );
        assert_eq!(
            k("---\nkind: Service\napiVersion: v1\n"),
            YamlKind::Manifest
        );
        assert_eq!(k("kind: Service\n"), YamlKind::Other);
        // Indented keys belong to some nested map, not to the document.
        assert_eq!(k("a:\n  apiVersion: v1\n  kind: Pod\n"), YamlKind::Other);
        assert_eq!(
            k("apiVersion: v1\nkind: ConfigMap\ndata:\n  x: {{ .Values.x }}\n"),
            YamlKind::Templated
        );
        assert_eq!(
            k("apiVersion: kustomize.config.k8s.io/v1beta1\nkind: Kustomization\n"),
            YamlKind::Kustomization
        );
        assert_eq!(k("name: ci\non: push\n"), YamlKind::Other);
        // Keys separated by a document boundary must not combine across documents.
        assert_eq!(k("apiVersion: v1\n---\nkind: Service\n"), YamlKind::Other);
        assert_eq!(
            k("apiVersion: v1\n---\napiVersion: v1\nkind: ConfigMap\n"),
            YamlKind::Manifest
        );
    }

    #[test]
    fn scan_uses_case_insensitive_extensions_and_ignores_parent_gitignore() {
        let outer = tree(
            "parent_ignore",
            &[
                (".gitignore", "repo/\n"),
                ("repo/db/INIT.SQL", "create table t (id int);"),
                (
                    "repo/deploy/WEB.YAML",
                    "apiVersion: apps/v1\nkind: Deployment\n",
                ),
            ],
        );
        let s = scan_project(&outer.join("repo"));
        assert_eq!(s.sql_dirs, BTreeMap::from([("db".to_string(), 1)]));
        assert_eq!(s.k8s_dirs, BTreeMap::from([("deploy".to_string(), 1)]));
        let _ = fs::remove_dir_all(&outer);
    }

    #[test]
    fn scan_finds_sql_manifests_and_language_roots_and_skips_noise() {
        let root = tree(
            "find",
            &[
                ("db/migrations/001.sql", "create table a(id int);"),
                ("db/migrations/002.sql", "alter table a add b int;"),
                ("deploy/web.yaml", "apiVersion: apps/v1\nkind: Deployment\n"),
                (
                    "deploy/kustomization.yaml",
                    "apiVersion: kustomize.config.k8s.io/v1beta1\nkind: Kustomization\n",
                ),
                (
                    "chart/templates/x.yaml",
                    "apiVersion: v1\nkind: Pod\nname: {{ .n }}\n",
                ),
                ("ci.yaml", "name: ci\n"),
                ("svc/pyproject.toml", ""),
                ("svc/app/main.py", "print(1)"),
                ("web/package.json", "{}"),
                ("web/tsconfig.json", "{}"),
                ("web/src/a.ts", ""),
                ("go.mod", "module x"),
                ("cmd/main.go", "package main"),
                ("node_modules/x/dep.sql", "select 1;"),
                (".hidden/y.sql", "select 1;"),
                ("ignored/z.sql", "select 1;"),
                (".gitignore", "ignored/\n"),
            ],
        );
        let s = scan_project(&root);
        assert_eq!(
            s.sql_dirs,
            BTreeMap::from([("db/migrations".to_string(), 2)])
        );
        assert_eq!(s.k8s_dirs, BTreeMap::from([("deploy".to_string(), 1)]));
        assert_eq!((s.templated_manifests, s.kustomizations), (1, 1));
        assert_eq!(s.manifests["svc"], BTreeSet::from([CodeLang::Python]));
        assert_eq!(s.manifests["."], BTreeSet::from([CodeLang::Go]));
        assert_eq!(
            s.manifests["web"],
            BTreeSet::from([CodeLang::JavaScript, CodeLang::TypeScript])
        );
        assert!(s.sources[&CodeLang::Python].contains("svc/app"));
        assert!(s.sources[&CodeLang::TypeScript].contains("web/src"));
        assert!(s.sources[&CodeLang::Go].contains("cmd"));
        assert!(!s.summary.truncated);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_entry_cap_stops_the_walk_deterministically_and_says_so() {
        let files: Vec<(String, &str)> = (0..50).map(|i| (format!("d/f{i:02}.sql"), "x")).collect();
        let refs: Vec<(&str, &str)> = files.iter().map(|(p, b)| (p.as_str(), *b)).collect();
        let root = tree("cap", &refs);
        let a = scan_project_with(&root, 10);
        let b = scan_project_with(&root, 10);
        assert!(a.summary.truncated);
        assert_eq!(a.summary.entries_visited, 10);
        // 1 directory entry + 9 files, in sorted order: the same ones every time.
        assert_eq!(a.sql_dirs, b.sql_dirs);
        assert_eq!(a.sql_dirs["d"], 9);
        let full = scan_project(&root);
        assert!(!full.summary.truncated);
        assert_eq!(full.sql_dirs["d"], 50);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn yaml_inspection_is_capped() {
        let files: Vec<(String, &str)> = (0..MAX_YAML_SNIFFED + 5)
            .map(|i| (format!("y/{i:04}.yaml"), "apiVersion: v1\nkind: Pod\n"))
            .collect();
        let refs: Vec<(&str, &str)> = files.iter().map(|(p, b)| (p.as_str(), *b)).collect();
        let root = tree("yamlcap", &refs);
        let s = scan_project(&root);
        assert_eq!(s.summary.yaml_files_inspected, MAX_YAML_SNIFFED);
        assert!(s.summary.yaml_inspection_truncated);
        assert_eq!(s.k8s_dirs["y"], MAX_YAML_SNIFFED);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn topmost_dirs_never_overlap() {
        let d = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            topmost_dirs(&d(&["a/b", "a", "c/d", "c/e"])),
            d(&["a", "c/d", "c/e"])
        );
        assert_eq!(topmost_dirs(&d(&[".", "a", "b/c"])), d(&["."]));
        assert_eq!(topmost_dirs(&d(&["ab", "a"])), d(&["a", "ab"]));
    }
}
