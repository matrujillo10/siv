//! `siv baseline freeze | prune | migrate | check` (ADR-013).

use super::{OutputFormat, emit_cli_error};
use clap::Subcommand;
use serde_json::json;
use siv_ir::verdict::ExitCode;
use siv_runner::{
    BaselineCommand, BaselinePlan, PlanAction, PlanError, RunOptions, apply_plan, check_against,
    describe_entry, load_baselines, plan_baseline, plan_migrate, run_project_detailed,
};
use std::path::Path;

#[derive(Debug, Subcommand)]
pub enum BaselineAction {
    /// Record violations of rules that declare `allow baseline`, or tighten an existing baseline
    /// by dropping its stale entries. Adding violations to an existing baseline needs --allow-grow.
    Freeze {
        /// Compare temporal inputs at the merge base, as in siv run --against
        #[arg(long)]
        against: Option<String>,
        /// Only this rule (default: every eligible rule)
        #[arg(long)]
        rule: Option<String>,
        /// Allow adding new violations to an existing baseline (an explicit, reviewable waiver)
        #[arg(long)]
        allow_grow: bool,
        /// Use the same concurrency limit as siv run --jobs
        #[arg(long)]
        jobs: Option<std::num::NonZeroUsize>,
    },
    /// Remove stale entries (violations that no longer occur); never adds any
    Prune {
        /// Compare temporal inputs at the merge base, as in siv run --against
        #[arg(long)]
        against: Option<String>,
        /// Only this rule (default: every eligible rule)
        #[arg(long)]
        rule: Option<String>,
        /// Use the same concurrency limit as siv run --jobs
        #[arg(long)]
        jobs: Option<std::num::NonZeroUsize>,
    },
    /// Convert legacy schema_version 1 baseline files to schema_version 2 without running
    /// extractors or changing recorded debt (preserves rules, tuples, source_hint, extra metadata,
    /// and historical params_hash; idempotent)
    Migrate {
        /// Only this rule (default: every committed baseline file)
        #[arg(long)]
        rule: Option<String>,
    },
    /// Check for new files, added violations and changes to frozen measurements
    ///
    /// Compare working-tree baselines with the exact Git revision. Exit 1 for a new file,
    /// a new violation or a retained violation whose measurement field was added, removed
    /// or replaced. Editing a frozen value for the same field and violation is an error
    /// (exit 3). Removing violations is allowed.
    Check {
        /// Git ref to compare against, e.g. origin/main
        #[arg(long)]
        against: String,
    },
}

pub fn cmd_baseline(project_root: &Path, format: OutputFormat, action: BaselineAction) -> ExitCode {
    match action {
        BaselineAction::Freeze {
            against,
            rule,
            allow_grow,
            jobs,
        } => modify(
            project_root,
            format,
            BaselineCommand::Freeze { allow_grow },
            against,
            rule.as_deref(),
            jobs,
        ),
        BaselineAction::Prune {
            against,
            rule,
            jobs,
        } => modify(
            project_root,
            format,
            BaselineCommand::Prune,
            against,
            rule.as_deref(),
            jobs,
        ),
        BaselineAction::Migrate { rule } => migrate(project_root, format, rule.as_deref()),
        BaselineAction::Check { against } => check(project_root, format, &against),
    }
}

fn modify(
    project_root: &Path,
    format: OutputFormat,
    command: BaselineCommand,
    against: Option<String>,
    rule: Option<&str>,
    jobs: Option<std::num::NonZeroUsize>,
) -> ExitCode {
    // Stale entries are what these commands act on, so they must not change the statuses.
    let opts = RunOptions {
        allow_stale: true,
        against,
        jobs,
        ..RunOptions::new(project_root)
    };
    let (report, state) = match run_project_detailed(&opts) {
        Ok(r) => r,
        Err(err) => {
            emit_cli_error(format, err.exit_code, &err.message);
            return err.exit_code;
        }
    };
    use siv_ir::verdict::L1State;
    if report.l1.status != L1State::Pass {
        let code = if report.l1.status == L1State::Fail && report.exit_code != ExitCode::Error {
            ExitCode::Fail
        } else {
            ExitCode::Error
        };
        let cause = report
            .l1
            .reason
            .as_deref()
            .or_else(|| report.l1.findings.first().map(|f| f.message.as_str()))
            .unwrap_or("no conclusive consistency result");
        emit_cli_error(
            format,
            code,
            &format!("baseline unchanged, L1 {}: {cause}", report.l1.status),
        );
        return code;
    }
    let plan = match plan_baseline(command, rule, &report, &state) {
        Ok(p) => p,
        Err(err) => {
            let code = match err {
                PlanError::Growth(_) => ExitCode::Fail,
                PlanError::UnknownRule(_) | PlanError::Refused(_) => ExitCode::Error,
            };
            emit_cli_error(format, code, &err.to_string());
            return code;
        }
    };
    if let Err(err) = apply_plan(project_root, &plan) {
        emit_cli_error(format, ExitCode::Error, &err.to_string());
        return ExitCode::Error;
    }
    if matches!(format, OutputFormat::Human) && plan.rules.is_empty() {
        if state.eligible_rules.is_disjoint(&state.active_rules) {
            println!("no eligible rules. Only the rule author can declare `allow baseline`");
        } else {
            println!("no baseline changes to apply");
        }
    } else {
        print_plan(&plan, format);
    }
    ExitCode::Pass
}

fn migrate(project_root: &Path, format: OutputFormat, rule: Option<&str>) -> ExitCode {
    let files = match load_baselines(project_root) {
        Ok(f) => f,
        Err(err) => {
            emit_cli_error(format, ExitCode::Error, &err.to_string());
            return ExitCode::Error;
        }
    };
    let plan = match plan_migrate(&files, rule) {
        Ok(p) => p,
        Err(err) => {
            emit_cli_error(format, ExitCode::Error, &err.to_string());
            return ExitCode::Error;
        }
    };
    if let Err(err) = apply_plan(project_root, &plan) {
        emit_cli_error(format, ExitCode::Error, &err.to_string());
        return ExitCode::Error;
    }
    if matches!(format, OutputFormat::Human) && plan.rules.is_empty() {
        println!("no baseline files to migrate");
    } else {
        print_plan(&plan, format);
    }
    ExitCode::Pass
}

fn print_plan(plan: &BaselinePlan, format: OutputFormat) {
    match format {
        OutputFormat::Json => {
            let rules: Vec<_> = plan
                .rules
                .iter()
                .map(|r| {
                    json!({
                        "rule": r.rule,
                        "action": match r.action {
                            PlanAction::Unchanged => "unchanged",
                            PlanAction::Write if r.existed => "updated",
                            PlanAction::Write => "created",
                            PlanAction::Delete => "deleted",
                        },
                        "added": r.added.len(),
                        "removed": r.removed.len(),
                        "kept": r.kept,
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "status": "OK", "rules": rules })).unwrap()
            );
        }
        OutputFormat::Human => {
            for r in &plan.rules {
                let what = match r.action {
                    PlanAction::Unchanged => format!("unchanged ({} entries)", r.kept),
                    PlanAction::Write if r.existed => format!(
                        "updated (+{} -{}, {} kept)",
                        r.added.len(),
                        r.removed.len(),
                        r.kept
                    ),
                    PlanAction::Write => format!("created ({} entries)", r.added.len()),
                    PlanAction::Delete => format!("deleted (-{} entries)", r.removed.len()),
                };
                println!("{}: {what}", r.rule);
            }
        }
    }
}

fn check(project_root: &Path, format: OutputFormat, git_ref: &str) -> ExitCode {
    let growth = match check_against(project_root, git_ref) {
        Ok(g) => g,
        Err(err) => {
            emit_cli_error(format, ExitCode::Error, &err.to_string());
            return ExitCode::Error;
        }
    };
    let code = if growth.is_empty() {
        ExitCode::Pass
    } else {
        ExitCode::Fail
    };
    match format {
        OutputFormat::Json => {
            let grown: Vec<_> = growth
                .iter()
                .map(|g| {
                    json!({
                        "rule": g.rule,
                        "new_file": g.new_file,
                        "added": g.added,
                        "reconfigured": g.reconfigured,
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "status": if growth.is_empty() { "OK" } else { "FAIL" },
                    "against": git_ref,
                    "exit_code": code.as_i32(),
                    "grown": grown,
                }))
                .unwrap()
            );
        }
        OutputFormat::Human => {
            if growth.is_empty() {
                println!("baselines did not grow relative to {git_ref}");
            } else {
                if growth.iter().any(|g| !g.reconfigured.is_empty()) {
                    println!("baseline changes require review relative to {git_ref}");
                } else {
                    println!("baselines grew relative to {git_ref}:");
                }
                for g in &growth {
                    if g.new_file && g.added.is_empty() {
                        println!("  {} (new empty baseline file)", g.rule);
                    }
                    let kind = if g.new_file {
                        " (new baseline file)"
                    } else {
                        ""
                    };
                    for e in &g.reconfigured {
                        println!(
                            "  {} (measurement changed, review required): {}",
                            g.rule,
                            describe_entry(e)
                        );
                    }
                    for e in &g.added {
                        println!("  {}{kind}: {}", g.rule, describe_entry(e));
                    }
                }
            }
        }
    }
    code
}
