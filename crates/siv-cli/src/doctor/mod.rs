mod scan;
mod stdlib;

use serde::Serialize;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct StackSignal {
    pub stack: String,
    pub evidence: Vec<String>,
    pub python_version_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolStatus {
    pub id: String,
    pub rung: String,
    pub languages: Vec<String>,
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub install_hint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub project_root: String,
    pub siv_initialized: bool,
    pub detected_stacks: Vec<StackSignal>,
    pub tools: Vec<ToolStatus>,
    pub recommended_missing: Vec<String>,
    /// What the bounded repository scan looked at (and whether it stopped early).
    pub scan: scan::ScanSummary,
    /// `siv-stdlib` extractors for the surfaces the scan found, with install commands and
    /// ready-to-paste `siv/deps.toml` + `siv/runtime.toml` snippets.
    pub stdlib_recommendations: Vec<stdlib::StdlibRecommendation>,
}

struct ToolSpec {
    id: &'static str,
    rung: &'static str,
    languages: &'static [&'static str],
    binaries: &'static [&'static str],
    version_args: &'static [&'static str],
    install_hint: &'static str,
    notes: Option<&'static str>,
}

const CANONICAL_TOOLS: &[ToolSpec] = &[
    ToolSpec {
        id: "z3",
        rung: "core",
        languages: &["all"],
        binaries: &["z3"],
        version_args: &["--version"],
        install_hint: "brew install z3  # or: apt-get install z3",
        notes: Some("Required by `siv verify` (L0/L1/L2 bounded model checking)"),
    },
    ToolSpec {
        id: "python3",
        rung: "rung-1-2-runtime",
        languages: &["python", "all"],
        binaries: &["python3.14", "python3.13", "python3.12", "python3"],
        version_args: &["--version"],
        install_hint: "brew install python@3.14  # or: uv python install 3.14",
        notes: Some("Powers sdk/python/ zero-dependency extractors and native Python `ast`"),
    },
    ToolSpec {
        id: "ast-grep",
        rung: "rung-2-ast",
        languages: &[
            "python",
            "typescript",
            "javascript",
            "go",
            "rust",
            "java",
            "kotlin",
            "c",
            "cpp",
            "csharp",
            "ruby",
            "swift",
        ],
        binaries: &["ast-grep", "sg"],
        version_args: &["--version"],
        install_hint: "brew install ast-grep  # or: npm i -g @ast-grep/cli",
        notes: Some("Polyglot Tree-sitter structural matcher (`sdk/python/siv_astgrep.py`)"),
    },
    ToolSpec {
        id: "scip-python",
        rung: "rung-3-scip",
        languages: &["python"],
        binaries: &["scip-python"],
        version_args: &["--version"],
        install_hint: "npm install -g @sourcegraph/scip-python",
        notes: Some("Pyright-backed SCIP indexer (`sdk/python/siv_scip.py`)"),
    },
    ToolSpec {
        id: "scip-typescript",
        rung: "rung-3-scip",
        languages: &["typescript", "javascript"],
        binaries: &["scip-typescript"],
        version_args: &["--version"],
        install_hint: "npm install -g @sourcegraph/scip-typescript",
        notes: Some("TypeScript Compiler API SCIP indexer (`sdk/python/siv_scip.py`)"),
    },
    ToolSpec {
        id: "scip-go",
        rung: "rung-3-scip",
        languages: &["go"],
        binaries: &["scip-go"],
        version_args: &["--version"],
        install_hint: "go install github.com/scip-code/scip-go/cmd/scip-go@latest",
        notes: Some("go/packages + go/types SCIP indexer (`sdk/python/siv_scip.py`)"),
    },
    ToolSpec {
        id: "rust-analyzer",
        rung: "rung-3-scip",
        languages: &["rust"],
        binaries: &["rust-analyzer"],
        version_args: &["--version"],
        install_hint: "rustup component add rust-analyzer",
        notes: Some("Run `rust-analyzer scip .` to produce `index.scip`"),
    },
    ToolSpec {
        id: "scip-java",
        rung: "rung-3-scip",
        languages: &["java", "scala", "kotlin"],
        binaries: &["scip-java"],
        version_args: &["--version"],
        install_hint: "cs install scip-java",
        notes: Some("JVM SCIP indexer (`sdk/python/siv_scip.py`)"),
    },
    ToolSpec {
        id: "semgrep",
        rung: "rung-4-5-cfg-taint",
        languages: &[
            "python",
            "typescript",
            "javascript",
            "go",
            "rust",
            "java",
            "kotlin",
            "ruby",
            "csharp",
        ],
        binaries: &["semgrep"],
        version_args: &["--version"],
        install_hint: "uv tool install semgrep  # or: brew install semgrep / pipx install semgrep",
        notes: Some("OSS CFG + intraprocedural taint engine (`sdk/python/siv_sarif.py`)"),
    },
    ToolSpec {
        id: "codeql",
        rung: "rung-4-5-cfg-taint",
        languages: &[
            "python",
            "typescript",
            "javascript",
            "go",
            "java",
            "csharp",
            "cpp",
            "ruby",
        ],
        binaries: &["codeql"],
        version_args: &["version", "--format=terse"],
        install_hint: "brew install --cask codeql",
        notes: Some(
            "Whole-program Datalog/taint (`sdk/python/siv_sarif.py`); private commercial repos require GHAS license",
        ),
    },
    ToolSpec {
        id: "node",
        rung: "runtime",
        languages: &["typescript", "javascript"],
        binaries: &["node"],
        version_args: &["--version"],
        install_hint: "brew install node",
        notes: Some("Required by `scip-python` and `scip-typescript`"),
    },
    ToolSpec {
        id: "uv",
        rung: "runtime",
        languages: &["python"],
        binaries: &["uv"],
        version_args: &["--version"],
        install_hint: "curl -LsSf https://astral.sh/uv/install.sh | sh",
        notes: None,
    },
];

pub fn run_doctor(project_root: &Path) -> DoctorReport {
    let canon_root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let siv_initialized = canon_root.join("siv/deps.toml").is_file();
    let mut detected_stacks = detect_stacks(&canon_root);
    let scan = scan::scan_project(&canon_root);
    stdlib::add_scanned_stacks(&mut detected_stacks, &scan);
    let tools: Vec<ToolStatus> = CANONICAL_TOOLS.iter().map(probe_tool).collect();
    let stdlib_recommendations = stdlib::recommend(&canon_root, &scan, &tools);

    let stack_names: Vec<&str> = detected_stacks.iter().map(|s| s.stack.as_str()).collect();
    let mut recommended_missing = Vec::new();
    for t in &tools {
        if t.installed {
            continue;
        }
        let relevant = t.id == "z3"
            || (t.id == "ast-grep" && !stack_names.is_empty())
            || t.languages
                .iter()
                .any(|l| stack_names.contains(&l.as_str()));
        // Only flag core + rung-2 + stack-matching rung-3 SCIP as immediate recommendations
        if relevant && (t.rung == "core" || t.rung == "rung-2-ast" || t.rung == "rung-3-scip") {
            recommended_missing.push(format!("{} ({}): {}", t.id, t.rung, t.install_hint));
        }
    }

    for rec in &stdlib_recommendations {
        if !rec.binary.installed {
            recommended_missing.push(format!(
                "{} (siv-stdlib {}): {}",
                rec.extractor,
                rec.surface,
                rec.install.first().map_or("Check PATH", String::as_str)
            ));
        }
    }

    DoctorReport {
        project_root: canon_root.to_string_lossy().to_string(),
        siv_initialized,
        detected_stacks,
        tools,
        recommended_missing,
        scan: scan.summary,
        stdlib_recommendations,
    }
}

pub fn print_doctor_human(report: &DoctorReport) {
    println!("siv doctor — {}", report.project_root);
    println!(
        "  siv initialized: {}",
        if report.siv_initialized {
            "yes (siv/deps.toml)"
        } else {
            "no (run `siv init`)"
        }
    );

    if report.detected_stacks.is_empty() {
        println!("  detected stacks: (none)");
    } else {
        println!("  detected stacks:");
        for s in &report.detected_stacks {
            let py = s
                .python_version_hint
                .as_deref()
                .map(|v| format!(" [python {v}]"))
                .unwrap_or_default();
            println!("    - {}{}: {}", s.stack, py, s.evidence.join(", "));
        }
    }

    println!("\nCanonical Toolset:");
    for t in &report.tools {
        if t.installed {
            let ver = t.version.as_deref().unwrap_or("installed");
            let p = t.path.as_deref().unwrap_or("");
            println!("  [OK]      {:16} {:19} {} ({})", t.id, t.rung, ver, p);
        } else {
            println!(
                "  [MISSING] {:16} {:19} install: {}",
                t.id, t.rung, t.install_hint
            );
        }
    }

    if !report.recommended_missing.is_empty() {
        println!("\nRecommended for detected stacks:");
        for rec in &report.recommended_missing {
            println!("  - {rec}");
        }
    }

    print_stdlib_human(report);
}

fn print_stdlib_human(report: &DoctorReport) {
    let scan = &report.scan;
    println!(
        "\nRepository scan: {} entries visited (limit {}), {} YAML file(s) inspected{}",
        scan.entries_visited,
        scan.entry_limit,
        scan.yaml_files_inspected,
        if scan.truncated {
            " — STOPPED AT THE LIMIT: the findings below are a lower bound"
        } else {
            ""
        }
    );
    if scan.yaml_inspection_truncated {
        println!("  (more YAML files exist than were inspected; some manifests may be missed)");
    }
    if report.stdlib_recommendations.is_empty() {
        println!(
            "\nsiv-stdlib extractors: no SQL files, Kubernetes manifests or Python/TypeScript/Go projects found."
        );
        return;
    }
    println!("\nsiv-stdlib extractors for what was found:");
    for r in &report.stdlib_recommendations {
        let b = &r.binary;
        let status = if !b.installed {
            "[MISSING]".to_string()
        } else if let Some(warning) = &b.warning {
            format!(
                "[WARNING] {} ({})",
                warning,
                b.path.as_deref().unwrap_or("")
            )
        } else {
            format!(
                "[OK] {} ({})",
                b.version
                    .as_deref()
                    .unwrap_or("installed, `--version` not answered"),
                b.path.as_deref().unwrap_or("")
            )
        };
        println!("  {} -> {}  {status}", r.detected, r.extractor);
        for e in &r.evidence {
            println!("      found: {e}");
        }
        if !b.installed || b.warning.is_some() {
            println!("      setup:");
            for cmd in &r.install {
                println!("        {cmd}");
            }
        }
        for i in &r.indexers {
            let state = if i.installed {
                format!("[OK] {}", i.version.as_deref().unwrap_or("installed"))
            } else {
                format!("[MISSING] install: {}", i.install)
            };
            println!("      indexer {} {state}", i.tool);
            println!("        in CI: {}", i.ci_command);
        }
        println!(
            "      starter ruleset: {} ({})",
            r.starter_ruleset.package, r.starter_ruleset.path
        );
        println!("      siv/deps.toml:");
        for line in r.deps_toml.lines() {
            println!("        {line}");
        }
        println!("      siv/runtime.toml:");
        for line in r.runtime_toml.lines() {
            println!("        {line}");
        }
        for n in &r.notes {
            println!("      note: {n}");
        }
    }
}

fn detect_stacks(root: &Path) -> Vec<StackSignal> {
    let mut out = Vec::new();

    // Python
    let mut py_ev = Vec::new();
    for f in [
        "pyproject.toml",
        "requirements.txt",
        "setup.py",
        "pyrightconfig.json",
        ".python-version",
    ] {
        if root.join(f).is_file() {
            py_ev.push(f.to_string());
        }
    }
    let py_ver = fs::read_to_string(root.join(".python-version"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if !py_ev.is_empty() {
        out.push(StackSignal {
            stack: "python".into(),
            evidence: py_ev,
            python_version_hint: py_ver,
        });
    }

    // TypeScript / JavaScript
    let mut ts_ev = Vec::new();
    for f in ["tsconfig.json", "package.json", "pnpm-workspace.yaml"] {
        if root.join(f).is_file() {
            ts_ev.push(f.to_string());
        }
    }
    if !ts_ev.is_empty() {
        let stack = if root.join("tsconfig.json").is_file() {
            "typescript"
        } else {
            "javascript"
        };
        out.push(StackSignal {
            stack: stack.into(),
            evidence: ts_ev,
            python_version_hint: None,
        });
    }

    // Go
    if root.join("go.mod").is_file() {
        out.push(StackSignal {
            stack: "go".into(),
            evidence: vec!["go.mod".into()],
            python_version_hint: None,
        });
    }

    // Rust
    if root.join("Cargo.toml").is_file() {
        out.push(StackSignal {
            stack: "rust".into(),
            evidence: vec!["Cargo.toml".into()],
            python_version_hint: None,
        });
    }

    // SQL migrations
    let mut sql_ev = Vec::new();
    for d in ["alembic", "migrations", "db/migrations", "prisma"] {
        if root.join(d).exists() {
            sql_ev.push(d.to_string());
        }
    }
    if !sql_ev.is_empty() {
        out.push(StackSignal {
            stack: "sql".into(),
            evidence: sql_ev,
            python_version_hint: None,
        });
    }

    // Kubernetes / Helm
    let mut k8s_ev = Vec::new();
    for d in ["k8s", "deploy", "charts", "helm"] {
        if root.join(d).is_dir() {
            k8s_ev.push(d.to_string());
        }
    }
    if !k8s_ev.is_empty() {
        out.push(StackSignal {
            stack: "kubernetes".into(),
            evidence: k8s_ev,
            python_version_hint: None,
        });
    }

    // Terraform
    if let Ok(entries) = fs::read_dir(root) {
        let tf_files: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                name.ends_with(".tf").then_some(name)
            })
            .take(3)
            .collect();
        if !tf_files.is_empty() {
            out.push(StackSignal {
                stack: "terraform".into(),
                evidence: tf_files,
                python_version_hint: None,
            });
        }
    }

    out
}

fn probe_tool(spec: &ToolSpec) -> ToolStatus {
    let resolved = resolve_binary(spec);
    let (installed, path, version) = match resolved {
        Some(p) => match read_version(&p, spec.version_args) {
            Some(ver) => (true, Some(p.to_string_lossy().to_string()), Some(ver)),
            None => (false, None, None),
        },
        None => (false, None, None),
    };

    ToolStatus {
        id: spec.id.to_string(),
        rung: spec.rung.to_string(),
        languages: spec.languages.iter().map(|s| (*s).to_string()).collect(),
        installed,
        path,
        version,
        install_hint: spec.install_hint.to_string(),
        notes: spec.notes.map(String::from),
    }
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn resolve_binary(spec: &ToolSpec) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for bin in spec.binaries {
        for dir in env::split_paths(&path_var) {
            let cand = dir.join(bin);
            if is_executable(&cand) {
                // Disambiguate `sg` on Linux (shadow newgrp) vs ast-grep: verify `--version` mentions ast-grep
                if *bin == "sg" {
                    if let Some(v) = read_version(&cand, &["--version"]) {
                        if !v.to_ascii_lowercase().contains("ast-grep") {
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
                return Some(cand);
            }
        }
    }
    None
}

fn read_version(bin: &Path, args: &[&str]) -> Option<String> {
    // Version probes run through the unified subprocess runner (bounded time, scrubbed env,
    // process-group kill). No address-space limit: Node/JVM based tools reserve large ranges.
    let spec = siv_process::SubprocessSpec::new(bin, args)
        .timeout(std::time::Duration::from_secs(10))
        .max_stdout_bytes(64 * 1024)
        .address_space_limit(siv_process::AddressSpaceLimit::Unlimited);
    let out = siv_process::run_subprocess(&spec).ok()?;
    if !out.success() {
        return None;
    }
    let text = if !out.stdout.is_empty() {
        out.stdout_lossy()
    } else {
        out.stderr
    };
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|s| s.chars().take(80).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_detects_rust_workspace_and_reports_canonical_tools() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
        let report = run_doctor(workspace_root);
        assert!(
            report.detected_stacks.iter().any(|s| s.stack == "rust"),
            "expected rust stack in {:?}",
            report.detected_stacks
        );
        let ids: Vec<&str> = report.tools.iter().map(|t| t.id.as_str()).collect();
        for required in [
            "z3",
            "python3",
            "ast-grep",
            "scip-python",
            "semgrep",
            "codeql",
        ] {
            assert!(
                ids.contains(&required),
                "missing canonical tool '{required}'"
            );
        }
    }
}
