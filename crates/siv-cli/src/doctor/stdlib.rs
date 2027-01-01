//! `siv doctor` recommendations for the first-party `siv-stdlib` extractors (ADR-011 amendment,
//! ADR-012 amendment 4): which of `siv-extract-sql`, `siv-extract-k8s` and `siv-extract-scip` a
//! repository can use, whether their binaries are installed, and a `siv/deps.toml` +
//! `siv/runtime.toml` snippet that is ready to paste.
//!
//! Detection comes from [`super::scan`] (real files, bounded walk). Every recommendation carries
//! the evidence it rests on; nothing is recommended for a surface the scan did not see.

use super::scan::{CodeLang, Scan, is_ancestor, topmost_dirs};
use super::{ToolStatus, read_version};
use serde::Serialize;
use siv_store::extractor::{extractor_bin_dir, resolve_stdlib_program};
use std::collections::BTreeSet;
use std::path::Path;

/// The siv repository, from the workspace `repository` field; used only for the source-tree fallback.
pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");

// Pin reviewed manifests that declare dependencies and use the per_target scope.
// Refresh this alongside incompatible extractor contract changes.
const STDLIB_REVISION: &str = "17d42d7805ea604e715dcceae3e671fc2adc6602";

/// Targets listed per recommendation; more are reported as a note, never silently dropped.
const MAX_TARGETS: usize = 8;

/// Whether the companion is available beside the host and what it reports for `--version`.
#[derive(Debug, Clone, Serialize)]
pub struct BinaryStatus {
    pub name: String,
    /// Resolved as a regular executable beside the host.
    pub installed: bool,
    /// Failure to resolve a companion or verify its reported version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub path: Option<String>,
    /// First line of `--version`; `None` with `installed` means the binary did not answer
    /// `--version` (a build older than the flag).
    pub version: Option<String>,
}

/// The starter ruleset that goes with a surface. They live in the siv repository; the project
/// adds them as dependencies like any other ruleset.
#[derive(Debug, Clone, Serialize)]
pub struct StarterRuleset {
    pub package: String,
    pub path: String,
}

/// A SCIP indexer to run in CI for one language root.
#[derive(Debug, Clone, Serialize)]
pub struct IndexerAdvice {
    pub language: CodeLang,
    pub tool: String,
    pub installed: bool,
    pub version: Option<String>,
    pub install: String,
    /// Run from the project root, producing the `index.scip` the extractor reads.
    pub ci_command: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StdlibRecommendation {
    /// `data` | `infra` | `code`: the suffix of the starter ruleset's name and path.
    pub surface: String,
    pub extractor: String,
    pub detected: String,
    pub evidence: Vec<String>,
    pub binary: BinaryStatus,
    /// Ordered setup hints. A binary bundle already includes the extractors.
    pub install: Vec<String>,
    /// Project-relative directories for `targets` in `siv/runtime.toml`.
    pub targets: Vec<String>,
    /// The snippet marks the extractor `trusted = true` (ADR-012 amendment 3).
    pub trusted_required: bool,
    pub starter_ruleset: StarterRuleset,
    /// Only for `code`: what to run in CI to produce the indexes.
    pub indexers: Vec<IndexerAdvice>,
    pub deps_toml: String,
    pub runtime_toml: String,
    pub notes: Vec<String>,
}

struct Surface {
    surface: &'static str,
    package: &'static str,
    /// Directory of the extractor package in the siv repository.
    dir: &'static str,
}

const DATA: Surface = Surface {
    surface: "data",
    package: "siv-extract-sql",
    dir: "stdlib/sql",
};
const INFRA: Surface = Surface {
    surface: "infra",
    package: "siv-extract-k8s",
    dir: "stdlib/k8s",
};
const CODE: Surface = Surface {
    surface: "code",
    package: "siv-extract-scip",
    dir: "stdlib/scip",
};

/// Adds the stacks the walk found below the root (a monorepo's `services/api/pyproject.toml`, a
/// `db/migrations` of `.sql` files, a `deploy/` of manifests) to the root-level detection.
pub fn add_scanned_stacks(stacks: &mut Vec<super::StackSignal>, scan: &Scan) {
    // `dir` is already evidence when the root-level detection named it (`migrations`, `k8s`).
    let mut add = |stack: &str, dir: &str, evidence: String| {
        if let Some(s) = stacks.iter_mut().find(|s| s.stack == stack) {
            let known = s.evidence.iter().any(|e| e.trim_end_matches('/') == dir);
            if !known && s.evidence.len() < 4 {
                s.evidence.push(evidence);
            }
        } else {
            stacks.push(super::StackSignal {
                stack: stack.to_string(),
                evidence: vec![evidence],
                python_version_hint: None,
            });
        }
    };
    for r in lang_roots(scan) {
        if r.dir != "." {
            let stack = match r.lang {
                CodeLang::Python => "python",
                CodeLang::TypeScript => "typescript",
                CodeLang::JavaScript => "javascript",
                CodeLang::Go => "go",
            };
            add(stack, &r.dir, format!("{}/", r.dir));
        }
    }
    for dir in topmost_dirs(scan.sql_dirs.keys()) {
        add("sql", &dir, format!("{dir}/*.sql"));
    }
    for dir in topmost_dirs(scan.k8s_dirs.keys()) {
        add("kubernetes", &dir, format!("{dir}/ (manifests)"));
    }
}

/// Recommendations for what `scan` found. `tools` are the probed canonical tools (for the SCIP
/// indexers); `root` decides whether the package is vendored inside the project.
pub fn recommend(root: &Path, scan: &Scan, tools: &[ToolStatus]) -> Vec<StdlibRecommendation> {
    let mut out = Vec::new();
    if let Some(r) = data(root, scan) {
        out.push(r);
    }
    if let Some(r) = infra(root, scan) {
        out.push(r);
    }
    if let Some(r) = code(root, scan, tools) {
        out.push(r);
    }
    out
}

fn data(root: &Path, scan: &Scan) -> Option<StdlibRecommendation> {
    if scan.sql_dirs.is_empty() {
        return None;
    }
    let targets = topmost_dirs(scan.sql_dirs.keys());
    let evidence = dir_evidence(&targets, |t| {
        let n: usize = scan
            .sql_dirs
            .iter()
            .filter(|(d, _)| *d == t || is_ancestor(t, d))
            .map(|(_, n)| n)
            .sum();
        format!("{t}: {n} .sql file(s)")
    });
    let mut notes = vec![
        "One target is one migration directory replayed to its final schema; a table defined by two targets is an error. Drop targets that are not schema migrations (seed data, ad-hoc queries).".to_string(),
    ];
    if !scan.alembic_dirs.is_empty() {
        notes.push("Alembic revisions are Python, which siv-extract-sql does not read; render them to SQL (`alembic upgrade --sql`) into a directory it can target.".into());
    }
    Some(finish(
        root,
        &DATA,
        "SQL files (migrations / DDL)",
        evidence,
        targets,
        Vec::new(),
        notes,
    ))
}

fn k8s_target_root(dir: &str) -> String {
    if dir == "." {
        return ".".to_string();
    }
    let parts: Vec<&str> = dir.split('/').collect();
    // Anchor at the innermost conventional Kubernetes root so monorepos like
    // `services/payments/k8s` and `services/billing/k8s` stay distinct, while
    // `deploy/base` and `deploy/overlays/prod` collapse to `deploy`.
    if let Some(idx) = parts.iter().rposition(|p| {
        matches!(
            *p,
            "k8s" | "kubernetes" | "deploy" | "deployments" | "manifests" | "charts" | "helm"
        )
    }) {
        return parts[..=idx].join("/");
    }
    if let Some(idx) = parts.iter().position(|p| matches!(*p, "base" | "overlays"))
        && idx > 0
    {
        return parts[..idx].join("/");
    }
    dir.to_string()
}

fn infra(root: &Path, scan: &Scan) -> Option<StdlibRecommendation> {
    if scan.k8s_dirs.is_empty() {
        return None;
    }
    // Selectors, backends and bindings resolve only inside one target, so manifests under a
    // conventional root (`deploy/base` and `deploy/overlays/prod`) collapse into that target, while
    // distinct services (`services/payments/k8s` and `services/billing/k8s`) stay separate.
    let tops: BTreeSet<String> = scan.k8s_dirs.keys().map(|d| k8s_target_root(d)).collect();
    let targets = topmost_dirs(tops.iter());
    let evidence = dir_evidence(&targets, |t| {
        let n: usize = scan
            .k8s_dirs
            .iter()
            .filter(|(d, _)| *d == t || is_ancestor(t, d))
            .map(|(_, n)| n)
            .sum();
        format!("{t}: {n} Kubernetes manifest file(s) (YAML with apiVersion and kind)")
    });
    let mut notes = vec![
        "References (selectors, backends, bindings) resolve only inside one target, so keep a whole application's manifests in one.".to_string(),
    ];
    if scan.templated_manifests > 0 {
        notes.push(format!(
            "{} YAML file(s) with apiVersion/kind contain template actions (`{{{{`): render Helm charts (`helm template`) into a directory and target that; the extractor fails on unrendered templates.",
            scan.templated_manifests
        ));
    }
    if scan.kustomizations > 0 {
        notes.push("Kustomize is not applied: overlays repeat object IDs and fail as duplicates, so target the rendered output (`kustomize build`) or exclude overlays with the `exclude` option.".into());
    }
    Some(finish(
        root,
        &INFRA,
        "Kubernetes manifests",
        evidence,
        targets,
        Vec::new(),
        notes,
    ))
}

/// A language root: the directory holding a manifest, for a language that has sources under it.
struct LangRoot {
    lang: CodeLang,
    dir: String,
}

fn lang_roots(scan: &Scan) -> Vec<LangRoot> {
    let has_sources = |lang: CodeLang, dir: &str| {
        scan.sources
            .get(&lang)
            .is_some_and(|dirs| dirs.iter().any(|s| s == dir || is_ancestor(dir, s)))
    };
    let has_unowned_sources = |lang: CodeLang, dir: &str| {
        scan.sources.get(&lang).is_some_and(|dirs| {
            dirs.iter().any(|s| {
                (s == dir || is_ancestor(dir, s))
                    && !scan
                        .tsconfig_dirs
                        .iter()
                        .any(|tc| is_ancestor(dir, tc) && (s == tc || is_ancestor(tc, s)))
            })
        })
    };
    let mut roots = Vec::new();
    for (dir, langs) in &scan.manifests {
        for lang in langs {
            match lang {
                CodeLang::Python | CodeLang::Go if has_sources(*lang, dir) => {
                    roots.push(LangRoot {
                        lang: *lang,
                        dir: dir.clone(),
                    });
                }
                // `tsconfig.json` makes a TypeScript project; `package.json` alone is JavaScript
                // unless the directory itself has TypeScript sources not owned by a nested `tsconfig.json`.
                CodeLang::TypeScript if has_sources(CodeLang::TypeScript, dir) => {
                    roots.push(LangRoot {
                        lang: CodeLang::TypeScript,
                        dir: dir.clone(),
                    });
                }
                CodeLang::JavaScript if !scan.tsconfig_dirs.contains(dir) => {
                    if has_unowned_sources(CodeLang::TypeScript, dir) {
                        roots.push(LangRoot {
                            lang: CodeLang::TypeScript,
                            dir: dir.clone(),
                        });
                    } else if has_unowned_sources(CodeLang::JavaScript, dir) {
                        roots.push(LangRoot {
                            lang: CodeLang::JavaScript,
                            dir: dir.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
    }
    roots.sort_by(|a, b| (&a.dir, a.lang).cmp(&(&b.dir, b.lang)));
    roots.dedup_by(|a, b| a.dir == b.dir && a.lang == b.lang);
    roots
}

fn code(root: &Path, scan: &Scan, tools: &[ToolStatus]) -> Option<StdlibRecommendation> {
    let roots = lang_roots(scan);
    if roots.is_empty() {
        return None;
    }
    let targets = topmost_dirs(roots.iter().map(|r| &r.dir));
    let evidence: Vec<String> = roots
        .iter()
        .map(|r| format!("{}: {} project", r.dir, lang_name(r.lang)))
        .collect();
    let project_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let indexers = roots
        .iter()
        .map(|r| indexer(r, &project_name, tools))
        .collect();
    let notes = vec![
        "Run the indexers in the same CI job as `siv run`, from the same revision as the sources: the extractor reads only the `.scip` files, so an index older than the code is not detected.".to_string(),
        "siv-extract-scip models scip-python, scip-typescript and scip-go indexes only; other languages (Rust, Java, ...) are not read.".to_string(),
    ];
    Some(finish(
        root,
        &CODE,
        "Python / TypeScript / Go code (SCIP indexes)",
        evidence,
        targets,
        indexers,
        notes,
    ))
}

fn lang_name(lang: CodeLang) -> &'static str {
    match lang {
        CodeLang::Python => "Python",
        CodeLang::TypeScript => "TypeScript",
        CodeLang::JavaScript => "JavaScript",
        CodeLang::Go => "Go",
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b'=')
        })
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn indexer(root: &LangRoot, project_name: &str, tools: &[ToolStatus]) -> IndexerAdvice {
    let (tool, command) = match root.lang {
        CodeLang::Python => {
            let name = if root.dir == "." {
                project_name.to_string()
            } else {
                root.dir.rsplit('/').next().unwrap_or(&root.dir).to_string()
            };
            (
                "scip-python",
                format!(
                    "scip-python index . --project-name {} --output index.scip",
                    shell_quote(&name)
                ),
            )
        }
        CodeLang::TypeScript => (
            "scip-typescript",
            "scip-typescript index --output index.scip".to_string(),
        ),
        CodeLang::JavaScript => (
            "scip-typescript",
            "scip-typescript index --infer-tsconfig --output index.scip".to_string(),
        ),
        CodeLang::Go => ("scip-go", "scip-go --output index.scip".to_string()),
    };
    let ci_command = if root.dir == "." {
        command
    } else {
        format!("(cd {} && {command})", shell_quote(&root.dir))
    };
    let status = tools.iter().find(|t| t.id == tool);
    IndexerAdvice {
        language: root.lang,
        tool: tool.to_string(),
        installed: status.is_some_and(|t| t.installed),
        version: status.and_then(|t| t.version.clone()),
        install: status.map(|t| t.install_hint.clone()).unwrap_or_default(),
        ci_command,
    }
}

fn dir_evidence(targets: &[String], describe: impl Fn(&str) -> String) -> Vec<String> {
    targets.iter().map(|t| describe(t)).collect()
}

fn finish(
    root: &Path,
    s: &Surface,
    detected: &str,
    evidence: Vec<String>,
    mut targets: Vec<String>,
    indexers: Vec<IndexerAdvice>,
    mut notes: Vec<String>,
) -> StdlibRecommendation {
    if targets.len() > MAX_TARGETS {
        notes.push(format!(
            "{} more target director(ies) were found than are listed ({} shown); add the rest by hand.",
            targets.len() - MAX_TARGETS,
            MAX_TARGETS
        ));
        targets.truncate(MAX_TARGETS);
    }
    // Resolve relative to the actual executable, never to the scanned repository or PATH.
    let bundle = extractor_bin_dir()
        .and_then(Path::parent)
        .filter(|dir| dir.join("BUILD.txt").is_file() && dir.join("FILES.sha256").is_file());
    let install = if bundle.is_some() {
        vec!["Restore the complete verified SIV bundle with matching executables in bin.".into()]
    } else {
        vec![
            format!(
                "Build {} from the same revision and profile beside siv.",
                s.package
            ),
            "Alternatively, use a complete verified SIV bundle.".into(),
        ]
    };
    // In-repo (vendored, or this is the siv repository itself) packages are trusted by default;
    // a git dependency is external and must be trusted explicitly (ADR-012 amendment 3).
    let vendored = root.join(s.dir).join("siv.extractor.toml").is_file();
    let (deps_toml, trusted) = if vendored {
        (
            format!(
                "[extractors]\n{} = {{ path = \"../{}\" }}\n",
                s.package, s.dir
            ),
            false,
        )
    } else if let Some(dir) = bundle {
        let path = dir.join("share/siv").join(s.dir);
        if !path.join("siv.extractor.toml").is_file() {
            notes.push("Missing bundled metadata. Restore the complete verified archive before using this snippet.".into());
        }
        (
            format!(
                "[extractors]\n{} = {{ path = {} }}\n",
                s.package,
                toml::Value::String(path.to_string_lossy().into_owned())
            ),
            true,
        )
    } else {
        // Source builds can point at the reviewed metadata, never a moving branch.
        (
            format!(
                "[extractors]\n{} = {{ git = \"{REPOSITORY_URL}\", rev = \"{STDLIB_REVISION}\", subdir = \"{}\" }}\n",
                s.package, s.dir
            ),
            true,
        )
    };
    let target_list = targets
        .iter()
        .map(|t| toml::Value::String(t.clone()).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut runtime_toml = format!("[extractors.{}]\ntargets = [{target_list}]\n", s.package);
    if trusted {
        runtime_toml.push_str(
            "# External package: it runs arbitrary code on your files. Review it, then trust it (ADR-012 amendment 3).\ntrusted = true\n",
        );
    }
    StdlibRecommendation {
        surface: s.surface.to_string(),
        extractor: s.package.to_string(),
        detected: detected.to_string(),
        evidence,
        binary: probe_binary(s.package),
        install,
        targets,
        trusted_required: trusted,
        starter_ruleset: StarterRuleset {
            package: format!("siv-stdlib-{}", s.surface),
            path: bundle.map_or_else(
                || format!("stdlib/rulesets/{}", s.surface),
                |dir| {
                    dir.join("share/siv/stdlib/rulesets")
                        .join(s.surface)
                        .display()
                        .to_string()
                },
            ),
        },
        indexers,
        deps_toml,
        runtime_toml,
        notes,
    }
}

/// Probe only the executable that a standard manifest would run.
fn probe_binary(name: &str) -> BinaryStatus {
    match resolve_stdlib_program(name) {
        Ok(path) => {
            let version = read_version(&path, &["--version"]);
            let expected = format!("{name} {}", env!("CARGO_PKG_VERSION"));
            let warning = (version.as_deref() != Some(expected.as_str())).then(|| {
                format!("Expected {expected}. Check the executables beside siv before running.")
            });
            BinaryStatus {
                name: name.to_string(),
                installed: true,
                warning,
                version,
                path: Some(path.to_string_lossy().into_owned()),
            }
        }
        Err(error) => BinaryStatus {
            name: name.to_string(),
            warning: Some(error.to_string()),
            installed: false,
            path: None,
            version: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::scan::scan_project;
    use super::*;
    use std::fs;

    fn project(tag: &str, files: &[&str]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("siv_doc_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for f in files {
            let p = root.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let body = if f.ends_with(".yaml") {
                "apiVersion: apps/v1\nkind: Deployment\n"
            } else {
                "x"
            };
            fs::write(p, body).unwrap();
        }
        root
    }

    fn recs(root: &Path) -> Vec<StdlibRecommendation> {
        recommend(root, &scan_project(root), &[])
    }

    #[test]
    fn nothing_is_recommended_for_a_repository_without_surfaces() {
        let root = project("none", &["README.md", "src/lib.rs", "Cargo.toml"]);
        assert!(recs(&root).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sql_files_recommend_the_sql_extractor_with_a_trusted_git_snippet() {
        let root = project("sql", &["db/migrations/001.sql", "db/migrations/002.sql"]);
        let r = recs(&root);
        assert_eq!(r.len(), 1);
        let r = &r[0];
        assert_eq!(
            (r.surface.as_str(), r.extractor.as_str()),
            ("data", "siv-extract-sql")
        );
        assert_eq!(r.targets, ["db/migrations"]);
        assert_eq!(r.evidence, ["db/migrations: 2 .sql file(s)"]);
        assert_eq!(r.starter_ruleset.package, "siv-stdlib-data");
        assert_eq!(r.starter_ruleset.path, "stdlib/rulesets/data");
        assert!(r.trusted_required);
        assert!(r.deps_toml.contains(&format!(
            "siv-extract-sql = {{ git = \"{REPOSITORY_URL}\", rev = \"{STDLIB_REVISION}\", subdir = \"stdlib/sql\" }}"
        )));
        assert!(
            r.runtime_toml
                .contains("[extractors.siv-extract-sql]\ntargets = [\"db/migrations\"]")
        );
        assert!(r.runtime_toml.contains("\ntrusted = true\n"));
        assert!(
            r.install
                .iter()
                .any(|c| c.contains("Build siv-extract-sql"))
        );
        assert!(r.install.iter().any(|c| c.contains("verified SIV bundle")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_vendored_package_is_a_path_dependency_and_needs_no_trust() {
        let root = project("vendored", &["db/001.sql", "stdlib/sql/siv.extractor.toml"]);
        let r = &recs(&root)[0];
        assert!(!r.trusted_required);
        assert!(
            r.deps_toml
                .contains("siv-extract-sql = { path = \"../stdlib/sql\" }"),
            "{}",
            r.deps_toml
        );
        assert!(!r.runtime_toml.contains("trusted"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_snippets_parse_as_the_manifests_siv_loads() {
        let root = project("parse", &["k8s/a.yaml", "db/1.sql", "go.mod", "main.go"]);
        for r in recs(&root) {
            let deps: siv_ir::manifest::DepsManifest = toml::from_str(&r.deps_toml)
                .unwrap_or_else(|e| panic!("{} deps.toml: {e}\n{}", r.extractor, r.deps_toml));
            assert!(deps.extractors.contains_key(&r.extractor));
            let rt: siv_ir::manifest::RuntimeManifest = toml::from_str(&r.runtime_toml)
                .unwrap_or_else(|e| {
                    panic!("{} runtime.toml: {e}\n{}", r.extractor, r.runtime_toml)
                });
            let cfg = &rt.extractors[&r.extractor];
            assert_eq!(cfg.trusted, r.trusted_required);
            assert!(
                cfg.targets
                    .iter()
                    .map(|target| target.path())
                    .eq(r.targets.iter())
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn kubernetes_manifests_recommend_the_k8s_extractor_and_note_helm_and_kustomize() {
        let root = project(
            "k8s",
            &["deploy/base/web.yaml", "deploy/overlays/prod/web.yaml"],
        );
        fs::write(
            root.join("deploy/kustomization.yaml"),
            "apiVersion: kustomize.config.k8s.io/v1beta1\nkind: Kustomization\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("chart/templates")).unwrap();
        fs::write(
            root.join("chart/templates/d.yaml"),
            "apiVersion: v1\nkind: Pod\nn: {{ .x }}\n",
        )
        .unwrap();
        let r = &recs(&root)[0];
        assert_eq!(
            (r.surface.as_str(), r.extractor.as_str()),
            ("infra", "siv-extract-k8s")
        );
        // Overlapping directories collapse into the topmost one.
        assert_eq!(r.targets, ["deploy"]);
        assert_eq!(r.starter_ruleset.path, "stdlib/rulesets/infra");
        let notes = r.notes.join("\n");
        assert!(
            notes.contains("helm template") && notes.contains("kustomize build"),
            "{notes}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn code_needs_a_manifest_and_sources_and_names_the_indexer_command_per_root() {
        let root = project(
            "code",
            &[
                "svc/pyproject.toml",
                "svc/app/main.py",
                "web/package.json",
                "web/tsconfig.json",
                "web/src/a.ts",
                "tools/package.json",
                "tools/run.js",
                "go.mod",
                "cmd/x/main.go",
                // a manifest without sources recommends nothing
                "empty/pyproject.toml",
            ],
        );
        let r = &recs(&root)[0];
        assert_eq!(
            (r.surface.as_str(), r.extractor.as_str()),
            ("code", "siv-extract-scip")
        );
        // The root go.mod covers every other directory: one scope reads all the indexes below it.
        assert_eq!(r.targets, ["."]);
        let cmds: Vec<(&str, &str)> = r
            .indexers
            .iter()
            .map(|i| (i.tool.as_str(), i.ci_command.as_str()))
            .collect();
        assert!(
            cmds.contains(&("scip-go", "scip-go --output index.scip")),
            "{cmds:?}"
        );
        assert!(
            cmds.contains(&(
                "scip-python",
                "(cd svc && scip-python index . --project-name svc --output index.scip)"
            )),
            "{cmds:?}"
        );
        assert!(
            cmds.contains(&(
                "scip-typescript",
                "(cd web && scip-typescript index --output index.scip)"
            )),
            "{cmds:?}"
        );
        assert!(
            cmds.contains(&(
                "scip-typescript",
                "(cd tools && scip-typescript index --infer-tsconfig --output index.scip)"
            )),
            "{cmds:?}"
        );
        assert!(!cmds.iter().any(|(_, c)| c.contains("empty")), "{cmds:?}");
        assert_eq!(r.starter_ruleset.package, "siv-stdlib-code");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sources_without_a_language_manifest_recommend_nothing() {
        let root = project("nomanifest", &["a.py", "b.go", "c.ts"]);
        assert!(recs(&root).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn monorepo_k8s_services_stay_distinct_and_ts_root_does_not_shadow() {
        let root = project(
            "mono",
            &[
                "services/payments/k8s/deploy.yaml",
                "services/billing/k8s/deploy.yaml",
                "package.json",
                "packages/web/tsconfig.json",
                "packages/web/src/app.ts",
            ],
        );
        let r = recs(&root);
        let k8s = r.iter().find(|x| x.extractor == "siv-extract-k8s").unwrap();
        assert_eq!(
            k8s.targets,
            ["services/billing/k8s", "services/payments/k8s"]
        );
        let code = r
            .iter()
            .find(|x| x.extractor == "siv-extract-scip")
            .unwrap();
        assert_eq!(code.targets, ["packages/web"]);
        assert_eq!(code.indexers.len(), 1);
        assert_eq!(
            code.indexers[0].ci_command,
            "(cd packages/web && scip-typescript index --output index.scip)"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn indexer_commands_shell_quote_names_and_dirs_when_needed() {
        assert_eq!(shell_quote("billing"), "billing");
        assert_eq!(shell_quote("services/api"), "services/api");
        assert_eq!(shell_quote("my app"), "'my app'");
        assert_eq!(shell_quote("a'b;c"), "'a'\\''b;c'");
        let idx = indexer(
            &LangRoot {
                lang: CodeLang::Python,
                dir: "services/my app".into(),
            },
            "root$proj",
            &[],
        );
        assert_eq!(
            idx.ci_command,
            "(cd 'services/my app' && scip-python index . --project-name 'my app' --output index.scip)"
        );
        let root_idx = indexer(
            &LangRoot {
                lang: CodeLang::Python,
                dir: ".".into(),
            },
            "root's app",
            &[],
        );
        assert_eq!(
            root_idx.ci_command,
            "scip-python index . --project-name 'root'\\''s app' --output index.scip"
        );
    }
}
