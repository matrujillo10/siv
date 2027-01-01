//! Source-to-verdict tests of a consumer's real configuration. No certification artifacts.
use super::{OutputFormat, emit_cli_error};
use serde::{Deserialize, Serialize};
use siv_ir::verdict::{ExitCode, GuaranteeReport, VerdictStatus};
use siv_runner::baseline::violation_ids;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    files: BTreeMap<String, Source>,
    expect: BTreeMap<String, Expect>,
}

/// Keep source names separate from stored names. A fixture can use a .bin
/// suffix so production extractors don't pick up test inputs by accident.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Source {
    Text(String),
    File { from: String },
}

impl Source {
    fn bytes(&self, dir: &Path) -> Result<Vec<u8>, String> {
        match self {
            Self::Text(text) => Ok(text.as_bytes().to_vec()),
            Self::File { from } => {
                if from.contains(['/', '\\', ':']) || matches!(from.as_str(), "" | "." | "..") {
                    return Err(format!(
                        "expected a sibling fixture file name, got {from:?}"
                    ));
                }
                let path = dir.join(from);
                let metadata = fs::symlink_metadata(&path).map_err(|e| format!("{from}: {e}"))?;
                if !metadata.is_file() {
                    return Err(format!("expected a regular fixture file at {from:?}"));
                }
                fs::read(&path).map_err(|e| format!("{from}: {e}"))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Pass,
    Fail,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Expect {
    Outcome(Outcome),
    /// Exact set of violating tuples. Order matters within each tuple.
    Subjects {
        fail: Vec<Vec<String>>,
    },
}

#[derive(Serialize)]
struct CaseResult {
    case: String,
    exit_code: ExitCode,
    diagnostics: Vec<String>,
}

impl CaseResult {
    fn error(&mut self, message: String) {
        self.exit_code = ExitCode::Error;
        self.diagnostics.push(message);
    }

    fn mismatch(&mut self, message: String) {
        if self.exit_code == ExitCode::Pass {
            self.exit_code = ExitCode::Fail;
        }
        self.diagnostics.push(message);
    }

    fn compare(&mut self, case: &Case, report: &GuaranteeReport) {
        if !report
            .extractors
            .iter()
            .flat_map(|e| &e.targets)
            .any(|t| t.matched_files > 0)
        {
            self.error(
                "no extractor selected a fixture file. Check targets and file patterns".into(),
            );
        }
        for name in case.expect.keys() {
            if !report.verdicts.iter().any(|v| &v.rule == name) {
                self.error(format!("expected rule '{name}' is not active"));
            }
        }
        for v in &report.verdicts {
            // All violations must be attributed. Unmentioned rules may pass.
            let expected = case.expect.get(&v.rule);
            let status = match expected {
                None | Some(Expect::Outcome(Outcome::Pass)) => VerdictStatus::Pass,
                _ => VerdictStatus::Fail,
            };
            if v.status != status {
                self.mismatch(format!(
                    "{}: expected {status}, observed {} ({} findings)",
                    v.rule,
                    v.status,
                    v.findings.len()
                ));
                continue;
            }
            if let Some(Expect::Subjects { fail }) = expected {
                let actual: BTreeSet<_> = v.findings.iter().map(violation_ids).collect();
                let expected: BTreeSet<_> = fail.iter().cloned().collect();
                if actual != expected {
                    self.mismatch(format!(
                        "{}: expected violating tuples {expected:?}, observed {actual:?}",
                        v.rule
                    ));
                }
            }
        }
    }
}

fn read_case(path: &Path) -> Result<Case, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let case: Case = toml::from_str(&text).map_err(|e| e.to_string())?;
    if case.files.is_empty() || case.expect.is_empty() {
        return Err("a case needs source files and at least one explicit rule expectation".into());
    }
    for (rule, expected) in &case.expect {
        if let Expect::Subjects { fail } = expected
            && (fail.is_empty() || fail.iter().collect::<BTreeSet<_>>().len() != fail.len())
        {
            return Err(format!(
                "'{rule}' needs one or more distinct violating tuples"
            ));
        }
    }
    Ok(case)
}

fn evaluate(root: &Path) -> Result<Vec<CaseResult>, String> {
    let dir = root.join("siv/integration");
    if !fs::symlink_metadata(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .is_dir()
    {
        return Err(format!(
            "expected an integration directory at {}",
            dir.display()
        ));
    }
    let mut paths = Vec::new();
    for item in fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let entry = item.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.extension().is_some_and(|x| x == "toml") {
            if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
                return Err(format!(
                    "expected a regular fixture file at {}",
                    path.display()
                ));
            }
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return Err("no integration cases found in siv/integration/*.toml".into());
    }
    paths.sort();
    let project = siv_pkg::load_project(root).map_err(|e| e.to_string())?;
    let mut results = Vec::new();
    for path in paths {
        let mut result = CaseResult {
            case: path.file_name().unwrap().to_string_lossy().into_owned(),
            exit_code: ExitCode::Pass,
            diagnostics: Vec::new(),
        };
        let run_case = || {
            let case = read_case(&path)?;
            let inputs = case
                .files
                .iter()
                .map(|(key, src)| Ok((key.clone(), src.bytes(&dir)?)))
                .collect::<Result<_, String>>()?;
            let report = siv_runner::evaluate_fixture(&project, &inputs).map_err(|e| e.message)?;
            Ok((case, report))
        };
        match run_case() {
            Ok((case, report)) => result.compare(&case, &report),
            Err(err) => result.error(err),
        }
        results.push(result);
    }
    Ok(results)
}

pub fn run(root: &Path, format: OutputFormat) -> ExitCode {
    let cases = match evaluate(root) {
        Ok(cases) => cases,
        Err(error) => {
            emit_cli_error(format, ExitCode::Error, &error);
            return ExitCode::Error;
        }
    };
    let code = cases
        .iter()
        .map(|r| r.exit_code)
        .max_by_key(|c| c.as_i32())
        .unwrap_or(ExitCode::Error);
    match format {
        OutputFormat::Json => {
            println!("{}", serde_json::json!({"exit_code": code, "cases": cases}))
        }
        OutputFormat::Human => {
            for case in &cases {
                let status = match case.exit_code {
                    ExitCode::Pass => "PASS",
                    ExitCode::Fail => "FAIL",
                    _ => "ERROR",
                };
                println!("[INTEGRATION {status}] {}", case.case);
                for msg in &case.diagnostics {
                    println!("  {msg}");
                }
            }
        }
    }
    code
}
