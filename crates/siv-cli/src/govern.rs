//! CLI wiring only. Authorization never loads the project or calls evaluation.
use super::{CliFormat, ExitCode};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use siv_governance::{
    authorization::{AuthorizationContext, Mode, authorize},
    policy::Decision,
    report::{EvaluationReport, ValidationOptions},
};
use siv_governance_eval::{Options, PullRequest, evaluate};
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Args, Default)]
pub struct RunArgs {
    /// Persist the portable JSON evaluation report.
    #[arg(long)]
    report: Option<PathBuf>,
    /// Use an independent executable search path for the protected verifier.
    #[arg(long)]
    reference_path: Option<OsString>,
    /// Use an independent executable search path for the proposed verifier.
    #[arg(long)]
    proposed_path: Option<OsString>,
    /// Skip automatic extraction, verification and L1 cache reads and writes. Governance always uses independent stores.
    #[arg(long)]
    pub no_cache: bool,
}

#[derive(Debug, Args, Default)]
struct EvaluateArgs {
    /// Exact protected revision. Locally defaults to the merge base with the default branch.
    #[arg(long)]
    against: Option<String>,
    #[command(flatten)]
    run: RunArgs,
    /// Accepted for existing protected workflows. Candidate consistency is always required.
    #[arg(long)]
    pub l1: bool,
}
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct Govern {
    #[command(subcommand)]
    action: Option<Action>,
    #[command(flatten)]
    evaluation: EvaluateArgs,
}
#[derive(Debug, Subcommand)]
enum Action {
    /// Compare both verifiers on the candidate system, without fetching approvals.
    Evaluate(EvaluateArgs),
    /// Authorize an evaluation report using the live, independently specified PR.
    Authorize {
        evaluation: PathBuf,
        #[arg(long,default_value="github",value_parser=["github"])]
        provider: String,
        #[arg(long)]
        repository: Option<String>,
        #[arg(long)]
        pr: Option<u64>,
        #[arg(long,value_enum,default_value_t=Enforcement::Enforce)]
        mode: Enforcement,
        #[arg(long)]
        report: Option<PathBuf>,
    },
}
#[derive(Debug, Clone, Copy, ValueEnum)]
enum Enforcement {
    Enforce,
    Audit,
}

pub fn install(project: &Path, created: &mut Vec<String>, skipped: &mut Vec<String>) -> Result<()> {
    let dir = project.join(".github/workflows");
    fs::create_dir_all(&dir)?;
    for (name, body) in [
        (
            "siv-governance-evaluate.yml",
            include_str!("../templates/siv-governance-evaluate.yml"),
        ),
        (
            "siv-governance-authorize.yml",
            include_str!("../templates/siv-governance-authorize.yml"),
        ),
    ] {
        use std::io::Write;
        let item = format!(".github/workflows/{name}");
        match fs::File::create_new(dir.join(name)) {
            Ok(mut file) => {
                file.write_all(body.as_bytes())?;
                created.push(item);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => skipped.push(item),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn pr_event() -> Result<Option<PullRequest>> {
    if env::var("GITHUB_EVENT_NAME").as_deref() != Ok("pull_request") {
        return Ok(None);
    }
    let event: Value = serde_json::from_slice(&fs::read(env::var("GITHUB_EVENT_PATH")?)?)?;
    let pr = &event["pull_request"];
    let sha = |side: &str| {
        pr[side]["sha"]
            .as_str()
            .map(str::to_owned)
            .context("missing PR revision")
    };
    Ok(Some(PullRequest {
        repository: env::var("GITHUB_REPOSITORY")?,
        number: event["number"].as_u64().context("missing PR number")?,
        base: sha("base")?,
        head: sha("head")?,
        merge: env::var("GITHUB_SHA")?,
    }))
}
pub fn finish(result: Result<ExitCode>, fmt: CliFormat) -> ExitCode {
    match result {
        Ok(code) => code,
        Err(e) => {
            if matches!(fmt, CliFormat::Json) {
                println!("{}", json!({"status":"ERROR","error":format!("{e:#}")}));
            } else {
                eprintln!("governance error: {e:#}");
            }
            ExitCode::Error
        }
    }
}
pub fn cmd(project: &Path, fmt: CliFormat, args: Govern) -> Result<ExitCode> {
    match args.action.unwrap_or(Action::Evaluate(args.evaluation)) {
        Action::Evaluate(args) => local(project, fmt, args, Invocation::Evaluate),
        Action::Authorize {
            evaluation,
            repository,
            pr,
            mode,
            report,
            ..
        } => {
            let data: EvaluationReport = serde_json::from_slice(
                &fs::read(&evaluation).context("reading evaluation report")?,
            )?;
            let context = AuthorizationContext {
                repository: repository
                    .or_else(|| env::var("GITHUB_REPOSITORY").ok())
                    .unwrap_or_default(),
                pr: pr
                    .or_else(|| env::var("SIV_PR_NUMBER").ok()?.parse().ok())
                    .unwrap_or_default(),
            };
            let mode = match mode {
                Enforcement::Audit => Mode::Audit,
                Enforcement::Enforce => Mode::Enforce,
            };
            let result = authorize(&data, &context, mode, &siv_github::GitHubProvider::new());
            let value = json!(result);
            save(report.as_deref(), &value)?;
            render(
                fmt,
                &value,
                "Authorization",
                value["status"].as_str().unwrap_or("ERROR"),
                result.validation_exit_code,
            );
            Ok(ExitCode::try_from(result.exit_code() as u8).unwrap_or(ExitCode::Error))
        }
    }
}
pub fn combined(
    project: &Path,
    fmt: CliFormat,
    run: RunArgs,
    against: Option<String>,
    allow_stale: bool,
    explain: bool,
) -> ExitCode {
    let args = EvaluateArgs {
        run,
        against,
        l1: true,
    };
    match local(
        project,
        fmt,
        args,
        Invocation::Run {
            allow_stale,
            explain,
        },
    ) {
        Err(error) if matches!(fmt, CliFormat::Json) => {
            let message = format!("{error:#}");
            println!(
                "{}",
                json!({
                    "status": "ERROR",
                    "error": message,
                    "exit_code": ExitCode::Error,
                    "validation": super::report::json::aborted(ExitCode::Error, "governance", &[], &message),
                })
            );
            ExitCode::Error
        }
        result => finish(result, fmt),
    }
}

enum Invocation {
    Evaluate,
    Run { allow_stale: bool, explain: bool },
}

fn local(
    project: &Path,
    fmt: CliFormat,
    args: EvaluateArgs,
    invocation: Invocation,
) -> Result<ExitCode> {
    ensure!(
        !matches!(fmt, CliFormat::Sarif),
        "governance accepts human, json or markdown output"
    );
    let result = evaluate(&Options {
        project: project.into(),
        against: args.against,
        pull_request: pr_event()?,
        reference_path: args.run.reference_path,
        proposed_path: args.run.proposed_path,
        explain: matches!(invocation, Invocation::Run { explain: true, .. }),
        validation_options: ValidationOptions {
            l1: true,
            allow_stale: matches!(
                invocation,
                Invocation::Run {
                    allow_stale: true,
                    ..
                }
            ),
        },
    })?;
    let mut data = json!(result.report);
    let has = |d| {
        result
            .report
            .requests
            .iter()
            .any(|r| r.policy.decision == d)
    };
    let (status, code) = if has(Decision::Deny) {
        ("DENIED", ExitCode::Fail)
    } else if !result.report.complete {
        ("INCONCLUSIVE", ExitCode::NoEvidence)
    } else if has(Decision::RequireApproval) {
        ("PENDING_APPROVAL", ExitCode::Fail)
    } else {
        ("PASSED", ExitCode::Pass)
    };
    data["status"] = json!(status);
    save(args.run.report.as_deref(), &data)?;
    let mut exit = ExitCode::Pass;
    let mut validation = result.report.validation_exit_code;
    if matches!(invocation, Invocation::Run { .. }) {
        if let Some(Err(err)) = &result.validation {
            validation = Some(err.exit_code);
        }
        exit = combined_exit(validation.unwrap_or(ExitCode::NoEvidence), code);
        data["exit_code"] = json!(exit);
        if matches!(fmt, CliFormat::Json) {
            data["validation"] = match &result.validation {
                Some(Ok(report)) => json!(super::report::json::completed(report)),
                Some(Err(err)) => super::report::json::aborted(
                    err.exit_code,
                    err.phase,
                    &err.diagnostics,
                    &err.message,
                ),
                None => super::report::json::aborted(
                    ExitCode::NoEvidence,
                    "governance",
                    &[],
                    &result.report.diagnostics.join("\n"),
                ),
            };
        } else if let Some(Ok(report)) = &result.validation {
            print!("{}", super::report::human::render(report));
        }
    }
    render(fmt, &data, "Evaluation", status, validation);
    Ok(exit)
}

// Numeric exit codes are an external protocol, not a severity ordering.
fn combined_exit(validation: ExitCode, governance: ExitCode) -> ExitCode {
    use ExitCode::*;
    match (validation, governance) {
        (Error, _) | (_, Error) => Error,
        (Fail, _) | (_, Fail) => Fail,
        (NoEvidence, _) | (_, NoEvidence) => NoEvidence,
        (Pass, Pass) => Pass,
    }
}

fn save(path: Option<&Path>, data: &Value) -> Result<()> {
    if let Some(path) = path {
        fs::write(path, serde_json::to_vec_pretty(data)?)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}
fn render(fmt: CliFormat, data: &Value, phase: &str, status: &str, validation: Option<ExitCode>) {
    if matches!(fmt, CliFormat::Json) {
        println!("{}", serde_json::to_string_pretty(data).unwrap());
        return;
    }
    let md = matches!(fmt, CliFormat::Markdown);
    let heading = if md { "## " } else { "" };
    let quote = if md { "\x60" } else { "" };
    println!("{heading}SIV governance · {phase} · {status}\n");
    let validation = match validation {
        Some(ExitCode::Pass) => "PASS",
        Some(ExitCode::Fail) => "FAIL",
        Some(ExitCode::NoEvidence) => "NO_EVIDENCE",
        Some(ExitCode::Error) => "ERROR",
        None => "UNAVAILABLE",
    };
    println!("Candidate validation · {validation}");
    let options = &data["validation_options"];
    println!(
        "L1: {} · Allow stale baselines: {}\n",
        options["l1"], options["allow_stale"]
    );
    for d in data["diagnostics"].as_array().into_iter().flatten() {
        println!("- {}", d.as_str().unwrap_or_default());
    }
    for row in data["affected"].as_array().into_iter().flatten() {
        let rule = row["rule"].as_str().unwrap_or_default();
        let backend = row["backend"].as_str().unwrap_or_default();
        if row["rule_edit_without_observed_loss"] == true {
            println!(
                "- {rule} / {backend} · rule changed with no observed coverage or violation loss · protection {}",
                row["protection"]
            );
        }
        for example in row["lost_examples"].as_array().into_iter().flatten() {
            println!("  - {rule} / {backend} · lost violation in reference · {example}");
        }
    }
    for req in data["requests"].as_array().into_iter().flatten() {
        let decision = req["status"]
            .as_str()
            .or_else(|| req["policy"]["decision"].as_str())
            .unwrap_or_default();
        let rule = req["rule"].as_str().unwrap_or("project");
        let backend = req["backend"].as_str().unwrap_or("global");
        let op = req["operation"].as_str().unwrap_or_default();
        let id = req["id"].as_str().unwrap_or_default();
        println!("- {rule} / {backend} · {op} · {decision}\n  {quote}{id}{quote}");
        if req["policy"]["decision"] == "REQUIRE_APPROVAL" {
            for quorum in req["policy"]["requirements"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let group = &quorum["from"];
                let label = group
                    .as_str()
                    .or_else(|| group["github_team"].as_str())
                    .or_else(|| group["github_user"].as_str())
                    .unwrap_or("unknown");
                println!("  - {} × {label}", quorum["count"]);
            }
            if req["policy"]["require_pr_approval"] == true {
                println!("  - An approved PR is required");
            }
            if req["policy"]["mode"] == "explicit" {
                println!("  - {quote}/siv approve {id}{quote}");
            } else {
                println!("  - Approve through a PR review");
            }
        }
        for reason in req["pending_reasons"].as_array().into_iter().flatten() {
            println!("  - {}", reason.as_str().unwrap_or_default());
        }
        for q in req["requirements"].as_array().into_iter().flatten() {
            println!("  - {} {}/{}", q["from"], q["received"], q["required"]);
        }
        if op == "stale_exceptions" {
            for pair in req["change"]["exceptions"].as_array().into_iter().flatten() {
                println!("  - Remove stale exception {} on {}", pair[1], pair[0]);
            }
        }
        if let Some(evidence) = req["evidence"].as_object()
            && !evidence.is_empty()
        {
            println!("  {quote}{}{quote}", req["evidence"]);
        }
    }
}

impl RunArgs {
    pub fn governance_only(&self) -> bool {
        self.report.is_some() || self.reference_path.is_some() || self.proposed_path.is_some()
    }
}

#[test]
fn combined_run_uses_verdict_precedence_in_both_directions() {
    use ExitCode::*;
    let states = [Pass, NoEvidence, Fail, Error];
    for (i, validation) in states.iter().enumerate() {
        for (j, governance) in states.iter().enumerate() {
            assert_eq!(combined_exit(*validation, *governance), states[i.max(j)]);
        }
    }
}
