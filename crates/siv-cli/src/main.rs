// A closed downstream reader must not replace a verification result with a
// printing panic. Other stdout failures are technical errors.
fn write_output(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    if let Err(error) = io::stdout().lock().write_fmt(args)
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        let _ = writeln!(io::stderr(), "error writing stdout: {error}");
        process::exit(ExitCode::Error.as_i32());
    }
}

macro_rules! print {
    ($($arg:tt)*) => { crate::write_output(format_args!($($arg)*)) };
}

macro_rules! println {
    () => { print!("\n") };
    ($($arg:tt)*) => { print!("{}\n", format_args!($($arg)*)) };
}

mod baseline_cmd;
mod doctor;
mod emit_rules;
mod govern;
mod integration;
mod reference;
mod report;

use clap::{Parser, Subcommand, ValueEnum};
use siv_ir::ast::{Declaration, OpaqueRuleDecl, RuleDecl, ScenarioDecl};
use siv_ir::ir::ResolvedBinder;
use siv_ir::manifest::PackageKind;
use siv_ir::verdict::ExitCode;
use siv_l2::{ExtractorL2Report, L2Report, certify_extractor_package, certify_ruleset_package_in};
use siv_pkg::{PkgError, detect_package_kind, load_project, load_ruleset_package};
use siv_runner::{RunOptions, revoke_artifact, run_project, write_artifact};
use siv_solver::{
    AnalysisReport, CanExistResult, FindingKind, FindingSeverity, MergedModel, SolverConfig,
    VerificationLevel, analyze_model, check_can_exist, merge_l0_package_with_params,
    merge_l1_project,
};
use siv_store::{FactStore, FactStoreStats, ingest::ingest_checked};
use std::fs;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::process;

#[derive(Debug, Parser)]
#[command(
    name = "siv",
    version,
    long_version = option_env!("SIV_LONG_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
    about = "System Invariant Verifier — portable, verifiable engineering rules across code, data, infra, and deployment"
)]
struct Cli {
    /// Path to the consumer project root (defaults to current directory)
    #[arg(long, global = true, default_value = ".")]
    project: PathBuf,

    /// Output format (`sarif` is only supported by `siv run`)
    #[arg(long, global = true, value_enum, default_value_t = CliFormat::Human)]
    format: CliFormat,

    #[command(subcommand)]
    command: Command,
}

/// Values accepted by `--format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliFormat {
    Human,
    Json,
    /// Readable GitHub job summary for governance.
    Markdown,
    /// SARIF 2.1.0 (code-scanning annotations); `siv run` only.
    Sarif,
}

/// Formats every command except `siv run` can render.
#[derive(Debug, Clone, Copy)]
enum OutputFormat {
    Human,
    Json,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List this build's commands and arguments without loading a project
    Reference,

    /// Probe repository stacks and the canonical 6-rung extractor toolset
    Doctor,

    /// Scaffold the siv/ directory and add .siv/ to .gitignore
    Init {
        /// Install the two versioned GitHub Actions templates without replacing existing files.
        #[arg(long,value_parser=["github"])]
        ci: Option<String>,
    },

    /// Evaluate verifier changes or authorize a portable evaluation report.
    Govern(govern::Govern),

    /// Inspect the flattened effective Binder after resolving presets, imports, and overrides
    Binder {
        /// Print the resolved effective Binder
        #[arg(long)]
        resolved: bool,
    },

    /// Check package or project consistency and redundancy with Z3
    Check {
        /// Treat analysis warnings as failures (inconclusive checks are errors)
        #[arg(long)]
        strict: bool,
        /// Override the bounded solver's entity scope (minimum 1)
        #[arg(long)]
        scope: Option<usize>,
        /// Probe one scenario file for satisfiability instead of running the analysis.
        /// Supply exactly one scenario. Its expect clause does not affect the answer.
        #[arg(long)]
        can_exist: Option<PathBuf>,
    },

    /// Execute checks and produce the Guarantee Report
    Run {
        /// Run the static regime (the only regime in v1 and the default; accepted for explicit CI/script use)
        #[arg(long)]
        r#static: bool,
        /// Temporal run target (merge base), or exact protected revision with --govern.
        #[arg(long)]
        against: Option<String>,
        #[command(flatten)]
        evaluation: govern::RunArgs,
        /// Evaluate governance and block on outstanding approvals as well as validation failures.
        #[arg(long)]
        govern: bool,
        /// Evaluate the complete Git index, including verifier configuration.
        #[arg(long, conflicts_with_all=["govern","invalidate_cache"])]
        staged: bool,
        /// Clear automatic facts, verification evidence and L1 success after preflight. Repopulate unless --no-cache is also set.
        #[arg(long, conflicts_with = "govern")]
        invalidate_cache: bool,
        /// Limit concurrent extractors and Z3 combined (default: available parallelism, capped at 2).
        #[arg(long, conflicts_with = "govern")]
        jobs: Option<std::num::NonZeroUsize>,
        /// Do not fail a rule because its baseline has stale entries (ADR-013)
        #[arg(long)]
        allow_stale: bool,
        /// Include baselined findings in SARIF `results[]` as unchanged, suppressed results
        #[arg(long)]
        include_baselined: bool,
        /// Include ordered quantifier witnesses and compared values for declarative findings.
        #[arg(long)]
        explain: bool,
        /// Include wall-clock stage, extractor, rule and backend metrics (human or JSON).
        #[arg(long, conflicts_with = "govern")]
        profile: bool,
    },

    /// Manage monotonic baselines of pre-existing violations (siv/baselines/, ADR-013)
    Baseline {
        #[command(subcommand)]
        action: baseline_cmd::BaselineAction,
    },

    /// Inspect facts stored in the local SQLite Fact Store
    Facts {
        /// Print entity and relation counts grouped by type and extractor
        #[arg(long)]
        stats: bool,
    },

    /// Manage the local SQLite Fact Store cache (.siv/cache/facts.db)
    Cache {
        #[command(subcommand)]
        action: CacheCommand,
    },

    /// Generate rules.siv.md at the repository root (Slice 3)
    EmitRules {
        #[arg(long)]
        check: bool,
    },

    /// Validate JSONL against the declared producer schema and replace one scope in .siv/data/ingest.db.
    Ingest {
        /// Path to JSONL file or '-' for stdin
        #[arg(value_name = "SOURCE")]
        source: String,
        /// Optional logical extractor identifier (defaults to 'manual')
        #[arg(long, default_value = "manual")]
        extractor: String,
        /// Optional scope key for incremental replacement (defaults to source path)
        #[arg(long)]
        scope: Option<String>,
    },

    /// Run author scenarios or extractor fixtures without writing or revoking certificates
    Test {
        /// Test source fixtures in siv/integration/ against the project's extractors, binder and rules. Temporal extractors require [previous_files].
        #[arg(long, conflicts_with_all = ["path", "rule"])]
        integration: bool,
        /// Package directory (defaults to the project root)
        #[arg(value_name = "PACKAGE")]
        path: Option<PathBuf>,
        /// Test only this fully qualified rule and its applicable examples
        #[arg(long)]
        rule: Option<String>,
    },

    /// Certify an entire ruleset or extractor package
    Certify {
        /// Package directory (defaults to the project root)
        #[arg(value_name = "PACKAGE")]
        path: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum CacheCommand {
    /// Clear automatic facts, verification evidence and L1 success, or clear one extractor via --extractor
    Clear {
        #[arg(long)]
        extractor: Option<String>,
    },
}

fn main() {
    let cli = Cli::parse();
    let code = dispatch(cli);
    process::exit(code.as_i32());
}

/// `--format sarif` exists only for `siv run`: any other command is rejected like an invalid
/// argument (usage error, exit code 2 from the argument parser), never silently printed as text.
fn plain_format(format: CliFormat, command: &Command) -> OutputFormat {
    match format {
        CliFormat::Human => OutputFormat::Human,
        CliFormat::Json => OutputFormat::Json,
        CliFormat::Markdown => {
            if !matches!(
                command,
                Command::Govern(_) | Command::Run { govern: true, .. }
            ) {
                use clap::CommandFactory;
                Cli::command()
                    .error(
                        clap::error::ErrorKind::ArgumentConflict,
                        "markdown is available for governance only",
                    )
                    .exit();
            }
            OutputFormat::Human
        }
        CliFormat::Sarif => {
            if !matches!(command, Command::Run { .. }) {
                use clap::CommandFactory;
                Cli::command()
                    .error(
                        clap::error::ErrorKind::ArgumentConflict,
                        "`--format sarif` is only supported by `siv run` (use `--format json` or `human` here)",
                    )
                    .exit();
            }
            OutputFormat::Human
        }
    }
}

fn dispatch(cli: Cli) -> ExitCode {
    let format = plain_format(cli.format, &cli.command);
    match cli.command {
        Command::Reference => {
            reference::print(format);
            ExitCode::Pass
        }
        Command::Doctor => cmd_doctor(&cli.project, format),
        Command::Init { ci } => cmd_init(&cli.project, format, ci.is_some()),
        Command::Govern(args) => {
            govern::finish(govern::cmd(&cli.project, cli.format, args), cli.format)
        }
        Command::Binder { resolved } => {
            if !resolved {
                eprintln!("error: specify `siv binder --resolved` to print the effective Binder");
                return ExitCode::Error;
            }
            cmd_binder_resolved(&cli.project, format)
        }
        Command::Check {
            strict,
            scope,
            can_exist,
        } => cmd_check(&cli.project, format, strict, scope, can_exist.as_deref()),
        Command::Run {
            r#static: _,
            against,
            evaluation,
            govern,
            staged,
            invalidate_cache,
            jobs,
            allow_stale,
            include_baselined,
            explain,
            profile,
        } => {
            if profile && matches!(cli.format, CliFormat::Sarif) {
                eprintln!("error: --profile requires human or json output");
                return ExitCode::NoEvidence;
            }
            if govern {
                return govern::combined(
                    &cli.project,
                    cli.format,
                    evaluation,
                    against,
                    allow_stale,
                    explain,
                );
            }
            if evaluation.governance_only() {
                emit_run_error(
                    format,
                    ExitCode::Error,
                    "arguments",
                    &[],
                    "governance arguments require --govern",
                );
                return ExitCode::Error;
            }
            cmd_run(
                RunOptions {
                    project_root: cli.project,
                    no_cache: evaluation.no_cache,
                    staged,
                    against,
                    invalidate_cache,
                    jobs,
                    allow_stale,
                    explain,
                },
                cli.format,
                include_baselined,
                profile,
            )
        }
        Command::Baseline { action } => baseline_cmd::cmd_baseline(&cli.project, format, action),
        Command::Facts { stats } => {
            if !stats {
                emit_cli_error(
                    format,
                    ExitCode::Error,
                    "specify `siv facts --stats` to inspect the Fact Store",
                );
                return ExitCode::Error;
            }
            cmd_facts_stats(&cli.project, format)
        }
        Command::Cache { action } => match action {
            CacheCommand::Clear { extractor } => {
                cmd_cache_clear(&cli.project, format, extractor.as_deref())
            }
        },
        Command::EmitRules { check } => cmd_emit_rules(&cli.project, format, check),
        Command::Ingest {
            source,
            extractor,
            scope,
        } => cmd_ingest(&cli.project, format, &source, &extractor, scope.as_deref()),
        Command::Test {
            integration: true, ..
        } => integration::run(&cli.project, format),
        Command::Test { path, rule, .. } => cmd_test(
            &cli.project,
            path.as_deref().unwrap_or(&cli.project),
            rule.as_deref(),
            format,
        ),
        Command::Certify { path } => {
            let target = path.as_deref().unwrap_or(&cli.project);
            cmd_certify(target, &cli.project, format)
        }
    }
}

fn cmd_doctor(project_root: &Path, format: OutputFormat) -> ExitCode {
    let report = doctor::run_doctor(project_root);
    match format {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&report).unwrap());
        }
        OutputFormat::Human => {
            doctor::print_doctor_human(&report);
        }
    }
    ExitCode::Pass
}

fn cmd_init(project_root: &Path, format: OutputFormat, ci: bool) -> ExitCode {
    let siv_dir = project_root.join("siv");
    if let Err(e) = fs::create_dir_all(&siv_dir) {
        eprintln!("error: failed to create {}: {e}", siv_dir.display());
        return ExitCode::Error;
    }

    let project_name = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf())
        .file_name()
        .and_then(|s| s.to_str())
        .map(sanitize_ident)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "project".to_string());

    let templates: [(&str, String); 6] = [
        (
            "governance.siv",
            format!(
                "governance {project_name} {{
  approvals {{
    mode explicit
    allow_self_approval true
    require 1 from repository.writers
  }}
  governance_changes require approval
  default {{
    protection behavioral
    exceptions require approval
    baselines require approval
  }}
}}
"
            ),
        ),
        (
            "deps.toml",
            "# External rulesets, binder presets, extractors\n\n[rulesets]\n\n[presets]\n\n[extractors]\n"
                .to_string(),
        ),
        (
            "runtime.toml",
            "[solver]\nbinary = \"z3\"\ndefault_scope = 6\ntimeout_ms = 10000\n".to_string(),
        ),
        (
            "ruleset.siv",
            format!("ruleset {project_name} {{\n  // use <package>.<rule>\n}}\n"),
        ),
        (
            "binder.siv",
            format!("binder {project_name} {{\n  // import preset \"...\"\n  // bind <source> as <Metamodel.Subset>\n}}\n"),
        ),
        (
            "exceptions.siv",
            format!("exceptions {project_name} {{\n  // except <rule> for <source> because \"...\"\n}}\n"),
        ),
    ];

    let mut created = Vec::new();
    let mut skipped = Vec::new();
    for (filename, content) in templates {
        let target = siv_dir.join(filename);
        if target.exists() {
            skipped.push(format!("siv/{filename}"));
        } else if let Err(e) = fs::write(&target, content) {
            eprintln!("error: failed to write {}: {e}", target.display());
            return ExitCode::Error;
        } else {
            created.push(format!("siv/{filename}"));
        }
    }

    if ci && let Err(e) = govern::install(project_root, &mut created, &mut skipped) {
        emit_cli_error(
            format,
            ExitCode::Error,
            &format!("cannot install workflows: {e}"),
        );
        return ExitCode::Error;
    }

    // Ensure `.siv/` is ignored in `.gitignore`
    let gitignore_path = project_root.join(".gitignore");
    let mut gitignore_updated = false;
    let existing = fs::read_to_string(&gitignore_path).unwrap_or_default();
    let has_siv_ignore = existing
        .lines()
        .any(|l| matches!(l.trim(), ".siv" | ".siv/" | "/.siv" | "/.siv/"));
    if !has_siv_ignore {
        let mut next = existing;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(".siv/\n");
        if let Err(e) = fs::write(&gitignore_path, next) {
            eprintln!("error: failed to update {}: {e}", gitignore_path.display());
            return ExitCode::Error;
        }
        gitignore_updated = true;
    }

    match format {
        OutputFormat::Json => {
            let out = serde_json::json!({
                "status": "ok",
                "created": created,
                "skipped": skipped,
                "gitignore_updated": gitignore_updated,
            });
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
        }
        OutputFormat::Human => {
            println!("Initialized siv project in {}", project_root.display());
            for f in &created {
                println!("  + {f}");
            }
            for f in &skipped {
                println!("  = {f} (already exists)");
            }
            if gitignore_updated {
                println!("  + added `.siv/` to .gitignore");
            }
        }
    }

    ExitCode::Pass
}

fn cmd_binder_resolved(project_root: &Path, format: OutputFormat) -> ExitCode {
    match load_project(project_root) {
        Ok(project) => {
            match format {
                OutputFormat::Json => {
                    #[derive(serde::Serialize)]
                    struct Resolved<'a> {
                        #[serde(flatten)]
                        binder: &'a ResolvedBinder,
                        binding_sources: &'a siv_pkg::BindingSources,
                    }
                    let report = Resolved {
                        binder: &project.resolved_binder,
                        binding_sources: &project.binding_sources,
                    };
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                }
                OutputFormat::Human => {
                    print_resolved_binder(&project.resolved_binder);
                    let sources = &project.binding_sources;
                    for (kind, map) in [
                        ("entity", &sources.entities),
                        ("relation", &sources.relations),
                    ] {
                        for (selector, source) in map {
                            let origin = if source.manual { "ingest" } else { "extractor" };
                            println!(
                                "  {kind} {selector} uses {origin} {:?} ({})",
                                source.alias, source.name
                            );
                        }
                    }
                }
            }
            ExitCode::Pass
        }
        Err(err) => {
            let code = pkg_error_exit_code(&err);
            match format {
                OutputFormat::Json => {
                    let out = serde_json::json!({
                        "status": "ERROR",
                        "exit_code": code.as_i32(),
                        "message": err.to_string(),
                    });
                    println!("{}", serde_json::to_string_pretty(&out).unwrap());
                }
                OutputFormat::Human => {
                    eprintln!("error: {err}");
                }
            }
            code
        }
    }
}

fn cmd_check(
    root: &Path,
    format: OutputFormat,
    strict: bool,
    scope_override: Option<usize>,
    can_exist_path: Option<&Path>,
) -> ExitCode {
    let (model, level, mut solver_cfg) = match load_merged_model(root) {
        Ok(res) => res,
        Err((code, msg)) => {
            emit_cli_error(format, code, &msg);
            return code;
        }
    };

    if let Some(k) = scope_override {
        solver_cfg.scope = k;
    }

    if let Some(sc_path) = can_exist_path {
        let scenario = match load_single_scenario(sc_path) {
            Ok(s) => s,
            Err(msg) => {
                emit_cli_error(format, ExitCode::Error, &msg);
                return ExitCode::Error;
            }
        };
        return match check_can_exist(&model, &scenario, &solver_cfg) {
            Ok(res) => {
                print_can_exist(&res, format);
                if res.inconclusive {
                    ExitCode::Error
                } else if res.can_exist {
                    ExitCode::Pass
                } else {
                    ExitCode::Fail
                }
            }
            Err(e) => {
                emit_cli_error(format, ExitCode::Error, &e.to_string());
                ExitCode::Error
            }
        };
    }

    match analyze_model(&model, level, &solver_cfg) {
        Ok(mut report) => {
            // Promote before rendering so a timeout has the same technical
            // status in JSON, the human summary and the process exit code.
            if strict {
                for finding in &mut report.findings {
                    if finding.kind == FindingKind::Inconclusive {
                        finding.severity = FindingSeverity::Error;
                    }
                }
            }
            print_analysis_report(&report, format, strict);
            if report.has_errors() {
                ExitCode::Error
            } else if report.has_failures(strict) {
                ExitCode::Fail
            } else {
                ExitCode::Pass
            }
        }
        Err(e) => {
            emit_cli_error(format, ExitCode::Error, &e.to_string());
            ExitCode::Error
        }
    }
}

fn pkg_error_exit_code(err: &PkgError) -> ExitCode {
    match err {
        PkgError::BinderConflict { .. }
        | PkgError::ImportCycle { .. }
        | PkgError::UnknownOverrideTarget { .. } => ExitCode::Fail,
        _ => ExitCode::Error,
    }
}

fn load_merged_model(
    root: &Path,
) -> Result<(MergedModel, VerificationLevel, SolverConfig), (ExitCode, String)> {
    if root.join("siv/deps.toml").is_file() {
        let project =
            load_project(root).map_err(|err| (pkg_error_exit_code(&err), err.to_string()))?;

        let mut all_rules: Vec<RuleDecl> = Vec::new();
        let mut all_opaques: Vec<OpaqueRuleDecl> = Vec::new();
        for rs in project.rulesets.values() {
            for f in &rs.files {
                for d in &f.declarations {
                    match d {
                        Declaration::Rule(r) => all_rules.push(r.clone()),
                        Declaration::OpaqueRule(o) => all_opaques.push(o.clone()),
                        _ => {}
                    }
                }
            }
        }

        let mut merged = merge_l1_project(
            &project.type_env,
            &all_rules,
            &all_opaques,
            project.ruleset.as_ref(),
            &project.resolved_binder,
            project.exceptions.as_ref(),
        )
        .map_err(|e| (ExitCode::Error, e.to_string()))?;

        siv_runner::attribution::check_supply(&project, &mut merged)
            .map_err(|err| (ExitCode::Error, err))?;

        let cfg = SolverConfig::for_project(root, &project.runtime.solver)
            .map_err(|e| (ExitCode::Error, e.to_string()))?;
        Ok((merged, VerificationLevel::L1, cfg))
    } else if let Ok((PackageKind::Ruleset, _)) = detect_package_kind(root) {
        let pkg = load_ruleset_package(root).map_err(|e| (ExitCode::Error, e.to_string()))?;
        let env =
            siv_lang::typecheck_files(&pkg.files).map_err(|e| (ExitCode::Error, e.to_string()))?;
        let merged = merge_l0_package_with_params(&env, &pkg.files, &pkg.manifest.l2.params)
            .map_err(|e| (ExitCode::Error, e.to_string()))?;
        Ok((merged, VerificationLevel::L0, SolverConfig::default()))
    } else {
        Err((
            ExitCode::Error,
            format!(
                "no siv project (`siv/deps.toml`) or ruleset package (`siv.ruleset.toml`) found in '{}'",
                root.display()
            ),
        ))
    }
}

fn load_single_scenario(path: &Path) -> Result<ScenarioDecl, String> {
    let src = fs::read_to_string(path)
        .map_err(|e| format!("failed reading scenario '{}': {e}", path.display()))?;
    let file = siv_lang::parse_file(&path.to_string_lossy(), &src).map_err(|e| e.to_string())?;
    let mut scenarios = file.declarations.into_iter().filter_map(|d| match d {
        Declaration::Scenario(s) => Some(s),
        _ => None,
    });
    let first = scenarios.next().ok_or_else(|| {
        format!(
            "--can-exist requires exactly one scenario. File '{}' contains no `scenario` declaration",
            path.display()
        )
    })?;
    if let Some(second) = scenarios.next() {
        return Err(format!(
            "--can-exist requires exactly one scenario. File '{}' contains {} (first two: '{}', '{}'). Split the file or use `siv test <package>` to check the suite's expectations",
            path.display(),
            2 + scenarios.count(),
            first.name,
            second.name,
        ));
    }
    Ok(first)
}

fn emit_cli_error(format: OutputFormat, code: ExitCode, message: &str) {
    match format {
        OutputFormat::Json => {
            let out = serde_json::json!({
                "status": "ERROR",
                "exit_code": code.as_i32(),
                "message": message,
            });
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
        }
        OutputFormat::Human => {
            eprintln!("error: {message}");
        }
    }
}

fn print_analysis_report(report: &AnalysisReport, format: OutputFormat, strict: bool) {
    match format {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(report).unwrap());
        }
        OutputFormat::Human => {
            let level = match report.level {
                VerificationLevel::L0 => "L0 (Intrinsic)",
                VerificationLevel::L1 => "L1 (Composed)",
            };
            let fail_count = report
                .findings
                .iter()
                .filter(|f| {
                    f.severity == FindingSeverity::Fail
                        || (strict && f.severity == FindingSeverity::Warn)
                })
                .count();
            let err_count = report
                .findings
                .iter()
                .filter(|f| f.severity == FindingSeverity::Error)
                .count();
            let status = match (fail_count, err_count) {
                (0, 0) => "PASS".to_string(),
                (f, 0) => format!("FAIL ({f})"),
                (0, e) => format!("INCONCLUSIVE ({e})"),
                (f, e) => format!("FAIL ({f}) + INCONCLUSIVE ({e})"),
            };
            println!(
                "[{level} {status}] scope={} rules={} bound_classes={} exceptions_checked={} opaque={}",
                report.scope,
                report.rules_checked,
                report.bound_classes_checked,
                report.exceptions_checked,
                report.opaque_rules.len()
            );
            for f in &report.findings {
                let tag = match f.severity {
                    FindingSeverity::Fail => "FAIL",
                    FindingSeverity::Error => "INCONCLUSIVE",
                    FindingSeverity::Warn => {
                        if strict {
                            "FAIL(strict)"
                        } else {
                            "WARN"
                        }
                    }
                };
                println!("  [{tag}] {}: {}", f.subject, f.message);
                if !f.unsat_core.is_empty() {
                    println!("         conflicting core: {}", f.unsat_core.join(", "));
                }
            }
        }
    }
}

fn print_can_exist(res: &CanExistResult, format: OutputFormat) {
    match format {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(res).unwrap());
        }
        OutputFormat::Human => {
            if res.inconclusive {
                println!(
                    "[CAN-EXIST INCONCLUSIVE] Solver returned 'unknown' for scenario '{}' (scope={})",
                    res.scenario, res.scope
                );
            } else if res.can_exist {
                println!(
                    "[CAN-EXIST PASS] Scenario '{}' is permitted under active rules (scope={})",
                    res.scenario, res.scope
                );
            } else {
                println!(
                    "[CAN-EXIST BLOCKED] Scenario '{}' is forbidden by active rules (scope={})",
                    res.scenario, res.scope
                );
                if !res.blocking_core.is_empty() {
                    println!("  blocking core: {}", res.blocking_core.join(", "));
                }
            }
        }
    }
}

fn cmd_ingest(
    project_root: &Path,
    format: OutputFormat,
    source: &str,
    extractor_id: &str,
    scope_override: Option<&str>,
) -> ExitCode {
    let mut schemas = match siv_pkg::loader::load_ingest_schemas(project_root) {
        Ok(s) => s,
        Err(e) => {
            emit_cli_error(format, ExitCode::Error, &e.to_string());
            return ExitCode::Error;
        }
    };
    let Some(env) = schemas.remove(extractor_id) else {
        emit_cli_error(
            format,
            ExitCode::Error,
            &siv_pkg::loader::missing_ingest_schema(extractor_id),
        );
        return ExitCode::Error;
    };
    let schema = siv_store::ExtractorSchema::new(env);
    let db_path = FactStore::ingest_db_path(project_root);
    let mut store = match FactStore::open_ingest(project_root) {
        Ok(s) => s,
        Err(e) => {
            emit_cli_error(format, ExitCode::Error, &e.to_string());
            return ExitCode::Error;
        }
    };
    let scope_key = scope_override.unwrap_or(source);
    let res = if source == "-" {
        let stdin = io::stdin();
        ingest_checked(&mut store, stdin.lock(), extractor_id, scope_key, &schema)
    } else {
        match fs::File::open(source) {
            Ok(f) => ingest_checked(
                &mut store,
                BufReader::new(f),
                extractor_id,
                scope_key,
                &schema,
            ),
            Err(e) => {
                emit_cli_error(
                    format,
                    ExitCode::Error,
                    &format!("failed opening '{source}': {e}"),
                );
                return ExitCode::Error;
            }
        }
    };

    match res {
        Ok(stats) => {
            match format {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&stats).unwrap());
                }
                OutputFormat::Human => {
                    println!(
                        "Ingested {} entities and {} relations into {} (extractor='{}', scope='{}')",
                        stats.entities,
                        stats.relations,
                        db_path.display(),
                        stats.extractor_id,
                        stats.scope_key
                    );
                }
            }
            ExitCode::Pass
        }
        Err(e) => {
            emit_cli_error(format, ExitCode::Error, &e.to_string());
            ExitCode::Error
        }
    }
}

fn cmd_facts_stats(project_root: &Path, format: OutputFormat) -> ExitCode {
    let db_path = FactStore::default_db_path(project_root);
    let manual = FactStore::ingest_db_path(project_root);
    let (stats, exists) = if db_path.is_file() || manual.is_file() {
        let store = match if db_path.is_file() {
            FactStore::open_project(project_root)
        } else {
            FactStore::open_ingest(project_root)
        } {
            Ok(s) => s,
            Err(e) => {
                emit_cli_error(format, ExitCode::Error, &e.to_string());
                return ExitCode::Error;
            }
        };
        match store.stats() {
            Ok(s) => (s, true),
            Err(e) => {
                emit_cli_error(format, ExitCode::Error, &e.to_string());
                return ExitCode::Error;
            }
        }
    } else {
        (
            FactStoreStats {
                total_entities: 0,
                total_relations: 0,
                entities_by_type: Default::default(),
                entities_by_extractor: Default::default(),
                relations_by_name: Default::default(),
            },
            false,
        )
    };
    match format {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&stats).unwrap());
        }
        OutputFormat::Human => {
            let suffix = if exists { "" } else { " (no cache yet)" };
            println!(
                "Fact Store Stats ({} + {}){suffix} — entities={} relations={}",
                db_path.display(),
                manual.display(),
                stats.total_entities,
                stats.total_relations
            );
            if !stats.entities_by_extractor.is_empty() {
                println!("  Entities by extractor:");
                for (ext, count) in &stats.entities_by_extractor {
                    println!("    - {ext}: {count}");
                }
            }
            if !stats.entities_by_type.is_empty() {
                println!("  Entities by type:");
                for (ty, count) in &stats.entities_by_type {
                    println!("    - {ty}: {count}");
                }
            }
            if !stats.relations_by_name.is_empty() {
                println!("  Relations by name:");
                for (rel, count) in &stats.relations_by_name {
                    println!("    - {rel}: {count}");
                }
            }
        }
    }
    ExitCode::Pass
}

fn cmd_cache_clear(project_root: &Path, format: OutputFormat, extractor: Option<&str>) -> ExitCode {
    let db_path = FactStore::default_db_path(project_root);
    if !db_path.is_file() {
        match format {
            OutputFormat::Json => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "status": "CLEARED",
                        "db_path": db_path.display().to_string(),
                        "extractor": extractor,
                        "existed": false,
                    }))
                    .unwrap()
                );
            }
            OutputFormat::Human => match extractor {
                Some(ext) => println!(
                    "Nothing to clear for extractor '{ext}' ({} does not exist)",
                    db_path.display()
                ),
                None => println!("Nothing to clear ({} does not exist)", db_path.display()),
            },
        }
        return ExitCode::Pass;
    }
    let mut store = match FactStore::open_project(project_root) {
        Ok(s) => s,
        Err(e) => {
            emit_cli_error(format, ExitCode::Error, &e.to_string());
            return ExitCode::Error;
        }
    };
    let res = match extractor {
        Some(ext) => store.clear_extractor(ext),
        None => store.clear_all(),
    };
    if let Err(e) = res {
        emit_cli_error(format, ExitCode::Error, &e.to_string());
        return ExitCode::Error;
    }
    match format {
        OutputFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "status": "CLEARED",
                    "db_path": db_path.display().to_string(),
                    "extractor": extractor,
                }))
                .unwrap()
            );
        }
        OutputFormat::Human => match extractor {
            Some(ext) => println!(
                "Cleared cached facts for extractor '{ext}' in {}",
                db_path.display()
            ),
            None => println!("Cleared all cached facts in {}", db_path.display()),
        },
    }
    ExitCode::Pass
}

fn emit_run_error(
    format: OutputFormat,
    code: ExitCode,
    phase: &str,
    diagnostics: &[siv_runner::ExtractorDiagnostic],
    message: &str,
) {
    match format {
        OutputFormat::Json => {
            println!(
                "{}",
                report::json::aborted(code, phase, diagnostics, message)
            )
        }
        OutputFormat::Human => eprintln!("error: {message}"),
    }
}

fn cmd_run(
    opts: RunOptions,
    format: CliFormat,
    include_baselined: bool,
    profile: bool,
) -> ExitCode {
    let project_root = &opts.project_root;
    let run = if profile {
        siv_runner::run_project_profiled
    } else {
        run_project
    };
    match run(&opts) {
        Ok(report) => {
            match format {
                CliFormat::Json => println!(
                    "{}",
                    serde_json::to_string_pretty(&report::json::completed(&report)).unwrap()
                ),
                CliFormat::Human | CliFormat::Markdown => {
                    print!("{}", report::human::render(&report))
                }
                CliFormat::Sarif => println!(
                    "{}",
                    report::sarif::render(&report, project_root, include_baselined)
                ),
            }
            report.exit_code
        }
        Err(err) => {
            match format {
                CliFormat::Json => emit_run_error(
                    OutputFormat::Json,
                    err.exit_code,
                    err.phase,
                    &err.diagnostics,
                    &err.message,
                ),
                CliFormat::Human | CliFormat::Markdown => {
                    emit_cli_error(OutputFormat::Human, err.exit_code, &err.message)
                }
                CliFormat::Sarif => println!(
                    "{}",
                    report::sarif::render_error(&err.message, err.exit_code, project_root)
                ),
            }
            err.exit_code
        }
    }
}

fn cmd_emit_rules(project_root: &Path, format: OutputFormat, check: bool) -> ExitCode {
    let project = match load_project(project_root) {
        Ok(p) => p,
        Err(err) => {
            let code = pkg_error_exit_code(&err);
            emit_cli_error(format, code, &err.to_string());
            return code;
        }
    };

    let rendered = emit_rules::render_rules_markdown(&project);
    let out_path = project_root.join("rules.siv.md");

    if check {
        let existing = match fs::read_to_string(&out_path) {
            Ok(content) => Some(content),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                emit_cli_error(
                    format,
                    ExitCode::Error,
                    &format!("failed reading {}: {e}", out_path.display()),
                );
                return ExitCode::Error;
            }
        };
        if existing.as_deref() == Some(rendered.as_str()) {
            match format {
                OutputFormat::Json => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": "UP_TO_DATE",
                            "path": out_path.display().to_string(),
                        }))
                        .unwrap()
                    );
                }
                OutputFormat::Human => {
                    println!(
                        "[UP-TO-DATE] {} matches active rules and Binder",
                        out_path.display()
                    );
                }
            }
            return ExitCode::Pass;
        } else {
            match format {
                OutputFormat::Json => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": "STALE",
                            "path": out_path.display().to_string(),
                        }))
                        .unwrap()
                    );
                }
                OutputFormat::Human => {
                    eprintln!(
                        "[STALE] {} is missing or out of date — run `siv emit-rules`",
                        out_path.display()
                    );
                }
            }
            return ExitCode::Fail;
        }
    }

    if let Err(e) = fs::write(&out_path, &rendered) {
        emit_cli_error(
            format,
            ExitCode::Error,
            &format!("failed writing {}: {e}", out_path.display()),
        );
        return ExitCode::Error;
    }

    match format {
        OutputFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "status": "WRITTEN",
                    "path": out_path.display().to_string(),
                    "bytes": rendered.len(),
                }))
                .unwrap()
            );
        }
        OutputFormat::Human => {
            println!(
                "Generated {} ({} bytes)",
                out_path.display(),
                rendered.len()
            );
        }
    }
    ExitCode::Pass
}

fn cmd_test(
    project_root: &Path,
    pkg_dir: &Path,
    rule: Option<&str>,
    format: OutputFormat,
) -> ExitCode {
    let error = |message: &str| {
        emit_cli_error(format, ExitCode::Error, message);
        ExitCode::Error
    };
    match detect_package_kind(pkg_dir) {
        Ok((PackageKind::Ruleset, _)) => {
            let report = match siv_l2::test_ruleset_package_in(pkg_dir, rule, project_root) {
                Ok(report) => report,
                Err(e) => return error(&e.to_string()),
            };
            match format {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&report).unwrap())
                }
                OutputFormat::Human => {
                    let status = if report.passed { "PASS" } else { "FAIL" };
                    let selection = rule.map(|r| format!(" rule='{r}'")).unwrap_or_default();
                    println!("[TEST {status}] ruleset='{}'{selection}", report.package);
                    for warning in &report.warnings {
                        println!("  [WARN] {warning}");
                    }
                    for reason in &report.missing_expectations {
                        println!("  [FAIL] {reason}");
                    }
                    for name in &report.opaque_without_backend {
                        println!("  [FAIL] opaque rule '{name}' has no executable backend");
                    }
                    for backend in report.backends.iter().filter(|b| !b.passed) {
                        println!(
                            "  [FAIL] {}: {} failed comparisons, {} technical errors, {} tests",
                            backend.backend_id,
                            backend.scenarios_failed,
                            backend.technical_errors,
                            backend.scenarios_run
                        );
                        for d in &backend.discrepancies {
                            println!("  [FAIL] {}: {}", d.source, d.detail);
                        }
                    }
                    print_scenarios(&report.scenarios);
                }
            }
            if report.passed {
                ExitCode::Pass
            } else {
                ExitCode::Fail
            }
        }
        Ok((PackageKind::Extractor, _)) if rule.is_some() => {
            error("--rule requires a ruleset package")
        }
        Ok((PackageKind::Extractor, _)) => match certify_extractor_package(pkg_dir) {
            Ok(report) => {
                print_extractor_report(&report, format, false);
                if report.certified {
                    ExitCode::Pass
                } else {
                    ExitCode::Fail
                }
            }
            Err(e) => error(&e.to_string()),
        },
        Ok(_) => error("test requires a ruleset or extractor package"),
        Err(e) => error(&e.to_string()),
    }
}

fn cmd_certify(pkg_dir: &Path, project_root: &Path, format: OutputFormat) -> ExitCode {
    let kind = match detect_package_kind(pkg_dir) {
        Ok((k, _)) => k,
        Err(e) => {
            emit_cli_error(format, ExitCode::Error, &e.to_string());
            return ExitCode::Error;
        }
    };

    match kind {
        PackageKind::Ruleset => {
            let solver_cfg = match load_solver_config(project_root) {
                Ok(cfg) => cfg,
                Err(msg) => {
                    emit_cli_error(format, ExitCode::Error, &msg);
                    return ExitCode::Error;
                }
            };
            match certify_ruleset_package_in(
                pkg_dir,
                &solver_cfg,
                siv_runner::L2_MODELS_PER_POLARITY,
                project_root,
            ) {
                Ok(report) => {
                    // Persist (or revoke) artifacts before printing anything, so that a failure
                    // yields a single structured error document under `--format json`.
                    let artifact_lines = match persist_l2_artifacts(project_root, &report) {
                        Ok(lines) => lines,
                        Err(msg) => {
                            if matches!(format, OutputFormat::Human) {
                                print_l2_ruleset_report(&report, format);
                            }
                            emit_cli_error(format, ExitCode::Error, &msg);
                            return ExitCode::Error;
                        }
                    };
                    print_l2_ruleset_report(&report, format);
                    if matches!(format, OutputFormat::Human) {
                        for line in artifact_lines {
                            println!("{line}");
                        }
                    }
                    if report.certified {
                        ExitCode::Pass
                    } else {
                        ExitCode::Fail
                    }
                }
                Err(e) => {
                    let mut message = e.to_string();
                    if let siv_l2::L2Error::CertificationAborted { artifact_keys, .. } = &e {
                        for key in artifact_keys {
                            if let Err(err) = revoke_artifact(project_root, key) {
                                message.push_str(&format!("\nfailed to revoke {key}: {err}"));
                            }
                        }
                    }
                    emit_cli_error(format, ExitCode::Error, &message);
                    ExitCode::Error
                }
            }
        }
        PackageKind::Extractor => match certify_extractor_package(pkg_dir) {
            Ok(report) => {
                print_extractor_report(&report, format, true);
                if report.certified {
                    ExitCode::Pass
                } else {
                    ExitCode::Fail
                }
            }
            Err(e) => {
                emit_cli_error(format, ExitCode::Error, &e.to_string());
                ExitCode::Error
            }
        },
        other => {
            emit_cli_error(
                format,
                ExitCode::Error,
                &format!(
                    "L2 certification for {:?} packages is not implemented yet (supported: ruleset, extractor)",
                    other
                ),
            );
            ExitCode::Error
        }
    }
}

/// Persists (or revokes) the certification artifact of every custom Back-end in `report` under
/// `<project_root>/.siv/cache/l2/` so that `siv run --project <project_root>` reports the earned tier.
/// A Back-end that did not certify revokes any artifact stored under its current key.
fn persist_l2_artifacts(project_root: &Path, report: &L2Report) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    for b in &report.backends {
        let Some(inputs) = &b.certification else {
            continue;
        };
        match b.artifact().map_err(|e| e.to_string())? {
            Some(art) => {
                let path = write_artifact(project_root, &art).map_err(|e| e.to_string())?;
                lines.push(format!(
                    "  [L2 artifact] wrote {} (backend={}, tier={})",
                    path.display(),
                    b.backend_id,
                    art.tier
                ));
            }
            None => {
                if revoke_artifact(project_root, &inputs.key()).map_err(|e| e.to_string())? {
                    lines.push(format!(
                        "  [L2 artifact] revoked stale certification of backend={}",
                        b.backend_id
                    ));
                }
            }
        }
    }
    Ok(lines)
}

fn print_scenarios(scenarios: &[siv_l2::ScenarioOutcome]) {
    for sc in scenarios {
        let tag = if sc.passed { "PASS" } else { "FAIL" };
        println!(
            "  [scenario {tag}] {}/{} (expected={}, actual={})",
            sc.bucket, sc.name, sc.expected, sc.actual
        );
        if !sc.passed && !sc.expected_rules.is_empty() {
            for o in &sc.observations {
                match sc.expected_rules.get(&o.rule) {
                    Some(expected) if *expected != o.status => println!(
                        "    {} / {} expected {expected}, got {}",
                        o.rule, o.backend_id, o.status
                    ),
                    None if o.status != siv_ir::verdict::VerdictStatus::Pass => println!(
                        "    {} / {} reported an undeclared {}",
                        o.rule, o.backend_id, o.status
                    ),
                    _ => (),
                }
            }
            for rule in sc.expected_rules.keys() {
                if !sc.observations.iter().any(|o| &o.rule == rule) {
                    println!("    {rule} had no observation");
                }
            }
        }
    }
}

fn print_l2_ruleset_report(report: &L2Report, format: OutputFormat) {
    match format {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(report).unwrap());
        }
        OutputFormat::Human => {
            let status = if report.certified {
                "CERTIFIED"
            } else {
                "FAILED"
            };
            let l0 = match report.l0_scope {
                Some(scope) => format!(
                    "{} scope={scope}",
                    if report.l0_passed { "PASS" } else { "FAIL" }
                ),
                None => "SKIPPED (no declarative rules)".to_string(),
            };
            println!("[L2 {status}] ruleset='{}' l0={l0}", report.package);
            for msg in &report.l0_messages {
                println!("  [L0] {msg}");
            }
            for warning in &report.warnings {
                println!("  [WARN] {warning}");
            }
            for name in &report.opaque_without_backend {
                println!("  [NO_EVIDENCE] opaque rule '{name}' has no executable backend");
            }
            for gap in &report.missing_expectations {
                println!("  [NO_EVIDENCE] {gap}");
            }
            print_scenarios(&report.scenarios);
            for b in &report.backends {
                let tag = if b.certified { "PASS" } else { "FAIL" };
                println!(
                    "  [backend {tag}] {} (rule={}, tier={}, scenarios={}/{}, FP={}, FN={}, ERR={})",
                    b.backend_id,
                    b.rule,
                    b.tier,
                    b.scenarios_run.saturating_sub(b.scenarios_failed),
                    b.scenarios_run,
                    b.false_positives,
                    b.false_negatives,
                    b.technical_errors
                );
                if b.tier == siv_ir::verdict::L2Tier::Uncertified && b.scenarios_run == 0 {
                    println!("    [NO_EVIDENCE] no applicable scenarios");
                }
                if b.scenarios_skipped > 0 {
                    println!(
                        "    {} scenario(s) ran without a per-rule expectation and earned no credit",
                        b.scenarios_skipped
                    );
                }
                if b.positive_worlds_tested + b.negative_worlds_tested > 0 {
                    use siv_ir::verdict::CoverageKind;
                    let count = b.positive_worlds_exercising_guard;
                    let detail = match b.positive_worlds_coverage_kind {
                        Some(CoverageKind::Global) => " (global, no subject count)".to_owned(),
                        Some(CoverageKind::Witnesses | CoverageKind::WitnessTuples) => {
                            format!(" ({count} with witnesses)")
                        }
                        Some(CoverageKind::Entities | CoverageKind::Tuples) => {
                            format!(" ({count} with applicable subjects)")
                        }
                        Some(CoverageKind::Unknown) | None => String::new(),
                    };
                    println!(
                        "    Z3 worlds: {} positive{detail}, {} negative",
                        b.positive_worlds_tested, b.negative_worlds_tested
                    );
                }
                if b.semantics_mismatches > 0 {
                    println!(
                        "    SEMANTICS_MISMATCH x{}: internal siv error (SMT vs SQL oracle), not attributable to the Back-end",
                        b.semantics_mismatches
                    );
                }
                for d in &b.discrepancies {
                    println!(
                        "    - [{:?}] {} (frontend={}, backend={}): {}",
                        d.kind,
                        d.source,
                        d.frontend_status,
                        d.backend_status,
                        d.detail.replace('\n', "\n        ")
                    );
                }
            }
        }
    }
}

fn print_extractor_report(report: &ExtractorL2Report, format: OutputFormat, certifying: bool) {
    match format {
        OutputFormat::Json => {
            let json = if certifying {
                serde_json::to_string_pretty(report)
            } else {
                serde_json::to_string_pretty(&report.as_test_report())
            };
            println!("{}", json.unwrap());
        }
        OutputFormat::Human => {
            let status = match (certifying, report.certified) {
                (true, true) => "L2 CERTIFIED",
                (true, false) => "L2 FAILED",
                (false, true) => "TEST PASS",
                (false, false) => "TEST FAIL",
            };
            println!("[{status}] extractor='{}'", report.package);
            println!(
                "  [fixture coverage] {} input file(s) selected",
                report.selected_files
            );
            for gap in &report.coverage_gaps {
                println!("  [NO_EVIDENCE] {gap}");
            }
            if report.schema_checked {
                if report.schema_violations.is_empty() {
                    println!("  [schema conformance] PASS");
                } else {
                    println!(
                        "  [schema conformance] FAIL ({} violation(s))",
                        report.schema_violations.len()
                    );
                    for v in &report.schema_violations {
                        println!("    - {v}");
                    }
                }
            }
            for f in &report.fixtures {
                let tag = if f.passed { "PASS" } else { "FAIL" };
                println!(
                    "  [fixture {tag}] {} (entities={}/{}, relations={}/{}): {}",
                    f.size,
                    f.actual_entities,
                    f.expected_entities,
                    f.actual_relations,
                    f.expected_relations,
                    f.detail
                );
            }
            if let Some(inc) = report.incremental_determinism_passed {
                println!(
                    "  [incremental determinism] {}",
                    if inc { "PASS" } else { "FAIL" }
                );
                if let Some(detail) = &report.incremental_determinism_detail {
                    println!("    {detail}");
                }
            }
        }
    }
}

fn print_resolved_binder(b: &ResolvedBinder) {
    println!("Resolved Binder: {}", b.name);
    println!();

    println!("Bindings ({}):", b.bindings.len());
    for item in &b.bindings {
        let name_tag = item
            .qualified_name
            .as_deref()
            .map(|n| format!("[{n}] "))
            .unwrap_or_default();
        let filter_tag = item
            .filter
            .as_ref()
            .map(|e| format!(" where {e}"))
            .unwrap_or_default();
        println!(
            "  - {name_tag}{}{filter_tag}  ==>  {}",
            item.source_type,
            item.targets.join(", ")
        );
        println!("      defined at {}", item.defined_in);
        for ex in &item.exclusions {
            println!(
                "      exclude where {}  (because: \"{}\")  [{}]",
                ex.exclude_where, ex.because, ex.defined_in
            );
        }
    }

    if !b.relation_bindings.is_empty() {
        println!();
        println!("Relation Bindings ({}):", b.relation_bindings.len());
        for rb in &b.relation_bindings {
            println!(
                "  - {}  ==>  {}  [{}]",
                rb.source_relation,
                rb.targets.join(", "),
                rb.defined_in
            );
        }
    }

    if !b.unclassified_policies.is_empty() {
        println!();
        println!("Unclassified Policies ({}):", b.unclassified_policies.len());
        for u in &b.unclassified_policies {
            println!("  - {} => {}  [{}]", u.source_type, u.policy, u.defined_in);
        }
    }
}

fn load_solver_config(project_root: &Path) -> Result<SolverConfig, String> {
    let runtime_path = project_root.join("siv/runtime.toml");
    if !runtime_path.is_file() {
        return Ok(SolverConfig::default());
    }
    let text = fs::read_to_string(&runtime_path)
        .map_err(|e| format!("failed reading {}: {e}", runtime_path.display()))?;
    let rt: siv_ir::manifest::RuntimeManifest = toml::from_str(&text)
        .map_err(|e| format!("failed parsing {}: {e}", runtime_path.display()))?;
    SolverConfig::for_project(project_root, &rt.solver).map_err(|e| e.to_string())
}

fn sanitize_ident(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if out.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        out.insert(0, '_');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_ident_prefixes_digit_leading_names() {
        assert_eq!(sanitize_ident("my-billing-service"), "my_billing_service");
        assert_eq!(sanitize_ident("123-app"), "_123_app");
        assert_eq!(sanitize_ident("0svc"), "_0svc");
        assert_eq!(sanitize_ident(""), "");
    }
}
