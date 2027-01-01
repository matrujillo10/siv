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
    previous_files: Option<BTreeMap<String, Source>>,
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
struct SuiteResult {
    exit_code: ExitCode,
    cases: Vec<CaseResult>,
}

#[derive(Serialize)]
struct CaseResult {
    case: String,
    exit_code: ExitCode,
    errors: Vec<CaseError>,
    mismatches: Vec<Mismatch>,
}

#[derive(Serialize)]
struct CaseError {
    phase: &'static str,
    exit_code: ExitCode,
    message: String,
    extractors: Vec<siv_runner::ExtractorDiagnostic>,
}

impl From<String> for CaseError {
    fn from(message: String) -> Self {
        Self {
            phase: "fixture",
            exit_code: ExitCode::Error,
            message,
            extractors: Vec::new(),
        }
    }
}

impl From<siv_runner::RunProjectError> for CaseError {
    fn from(e: siv_runner::RunProjectError) -> Self {
        Self {
            phase: e.phase,
            exit_code: e.exit_code,
            message: e.message,
            extractors: e.diagnostics,
        }
    }
}

#[derive(Serialize)]
struct Mismatch {
    rule: String,
    expected_status: VerdictStatus,
    observed_status: VerdictStatus,
    missing: Vec<Vec<String>>,
    unexpected: Vec<Vec<String>>,
}

impl CaseResult {
    fn error(&mut self, error: CaseError) {
        self.exit_code = ExitCode::Error;
        self.errors.push(error);
    }

    fn compare(&mut self, case: &Case, report: &GuaranteeReport) {
        if !report
            .extractors
            .iter()
            .flat_map(|e| &e.targets)
            .chain(
                report
                    .snapshots
                    .iter()
                    .flat_map(|s| s.previous_targets.values().flatten()),
            )
            .any(|t| t.matched_files > 0)
        {
            self.error(
                "no extractor selected a fixture file. Check targets and file patterns"
                    .to_owned()
                    .into(),
            );
        }
        for name in case.expect.keys() {
            if !report.verdicts.iter().any(|v| &v.rule == name) {
                self.error(format!("expected rule '{name}' is not active").into());
            }
        }
        for v in &report.verdicts {
            // All violations must be attributed. Unmentioned rules may pass.
            let expected = case.expect.get(&v.rule);
            let status = match expected {
                None | Some(Expect::Outcome(Outcome::Pass)) => VerdictStatus::Pass,
                _ => VerdictStatus::Fail,
            };
            let (missing, unexpected) = match expected {
                Some(Expect::Subjects { fail }) => {
                    let actual: BTreeSet<_> = v.findings.iter().map(violation_ids).collect();
                    let wanted: BTreeSet<_> = fail.iter().cloned().collect();
                    (
                        wanted.difference(&actual).cloned().collect::<Vec<_>>(),
                        actual.difference(&wanted).cloned().collect::<Vec<_>>(),
                    )
                }
                _ if status == VerdictStatus::Pass => {
                    let tuples: BTreeSet<_> = v.findings.iter().map(violation_ids).collect();
                    (Vec::new(), tuples.into_iter().collect())
                }
                _ => (Vec::new(), Vec::new()),
            };
            if v.status != status || !missing.is_empty() || !unexpected.is_empty() {
                if self.exit_code == ExitCode::Pass {
                    self.exit_code = ExitCode::Fail;
                }
                self.mismatches.push(Mismatch {
                    rule: v.rule.clone(),
                    expected_status: status,
                    observed_status: v.status,
                    missing,
                    unexpected,
                });
            }
        }
    }
}

fn read_case(path: &Path) -> Result<Case, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let case: Case = toml::from_str(&text).map_err(|e| e.to_string())?;
    if (case.files.is_empty() && case.previous_files.as_ref().is_none_or(BTreeMap::is_empty))
        || case.expect.is_empty()
    {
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
            errors: Vec::new(),
            mismatches: Vec::new(),
        };
        let run_case = || -> Result<_, CaseError> {
            let case = read_case(&path)?;
            let load = |files: &BTreeMap<String, Source>| {
                files
                    .iter()
                    .map(|(key, src)| Ok((key.clone(), src.bytes(&dir)?)))
                    .collect::<Result<_, String>>()
            };
            let inputs = load(&case.files)?;
            let previous = case.previous_files.as_ref().map(load).transpose()?;
            let report = siv_runner::evidence::evaluate_fixture_with_previous(
                &project,
                &inputs,
                previous.as_ref(),
            )?;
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
            println!(
                "{}",
                serde_json::to_string(&SuiteResult {
                    exit_code: code,
                    cases
                })
                .expect("serializable integration results")
            )
        }
        OutputFormat::Human => {
            for case in &cases {
                let status = match case.exit_code {
                    ExitCode::Pass => "PASS",
                    ExitCode::Fail => "FAIL",
                    _ => "ERROR",
                };
                println!("[INTEGRATION {status}] {}", case.case);
                for e in &case.errors {
                    println!("  [{}] {}", e.phase, e.message);
                }
                for m in &case.mismatches {
                    println!(
                        "  {}: expected {}, observed {}",
                        m.rule, m.expected_status, m.observed_status
                    );
                    if !m.missing.is_empty() || !m.unexpected.is_empty() {
                        println!(
                            "    missing tuples {:?}, unexpected tuples {:?}",
                            m.missing, m.unexpected
                        );
                    }
                }
            }
        }
    }
    code
}
