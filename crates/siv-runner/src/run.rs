//! Library entry point of `siv run`: load the project, ingest/extract facts, project them through
//! the Binder, evaluate every rule (declarative + custom Back-ends) and aggregate the Guarantee
//! Report. The CLI is a thin wrapper around [`run_project`]; embedders and tests call it directly.

mod paired;

use crate::aggregator::{InvariantMeta, aggregate_verdicts, build_guarantee_report};
use crate::attribution;
use crate::backend_input::build_least_privilege_input;
use crate::baseline::{BaselineState, apply_baselines, load_baselines, params_hash};
use crate::certification::{
    CertificationEvidence, L2_MODELS_PER_POLARITY, RuleSubject, TierResolution,
    resolve_backend_tier_in,
};
use crate::declarative::eval_declarative_evidence;
use crate::evidence::{EvaluationOptions, RunEvidence, evaluation_db_path};
use crate::formal::{FormalEnvironment, run_formal_backend_in};
use crate::profile::{RuleTiming, Timings};
use crate::projector::{data_quality_verdict_for_rule, project_binder};
use crate::tolerances::Exceptions;
use crate::wasm::{WasmRunOptions, run_wasm_backend, run_wasm_backend_with};
use siv_ir::ast::{Declaration, OpaqueRuleDecl, RuleDecl};
use siv_ir::manifest::BackendExecution;
use siv_ir::profile::CacheReason;
use siv_ir::verdict::{
    BackendVerdict, ErrorDetail, ErrorKind, ExitCode, ExtractorReport, GuaranteeReport, L1Finding,
    L1Report, L1Severity, L1State, VerdictStatus,
};
use siv_pkg::{LoadedBackend, LoadedProject, PkgError};
use siv_solver::{
    FindingSeverity, MergedModel, SolverConfig, analyzer::analyze_runtime_l1, merge_l1_project,
};
use siv_store::{
    ExtractorPreflight, ExtractorSchema, FactStore, SnapshotCandidate, TemporalSnapshot,
    prepare_cli_extractor_for_verifier,
};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use thiserror::Error;

/// Inputs of [`run_project`] (`siv --project <root> run [--no-cache] [--invalidate-cache]`).
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Consumer project root (the directory containing `siv/deps.toml`).
    pub project_root: PathBuf,
    /// Pin the complete Git index before loading verifier configuration.
    pub staged: bool,
    /// PR comparison target. Overrides the project default.
    pub against: Option<String>,
    /// Bypass automatic cache reads and writes, keeping manual input visible.
    pub no_cache: bool,
    /// Clear automatic facts after successful preflight, even when bypassing the cache.
    pub invalidate_cache: bool,
    /// Maximum concurrent extraction and solver jobs. Auto uses at most two.
    pub jobs: Option<std::num::NonZeroUsize>,
    /// Do not fail a rule because its baseline has stale entries (ADR-013). The entries are
    /// still listed in the report.
    pub allow_stale: bool,
    /// Collect witnesses for declarative failures after the verdict is decided.
    pub explain: bool,
}

impl RunOptions {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            staged: false,
            against: None,
            no_cache: false,
            invalidate_cache: false,
            jobs: None,
            allow_stale: false,
            explain: false,
        }
    }
}

/// The run could not produce a Guarantee Report at all (project does not load, an extractor
/// failed, the store is unusable, ...). `exit_code` is the process exit code `siv run` maps it to:
/// [`ExitCode::Fail`] for Binder/override conflicts and import cycles, [`ExitCode::Error`]
/// otherwise. Never a silent PASS.
#[derive(Debug, Error)]
#[error("{message}")]
pub struct RunProjectError {
    pub exit_code: ExitCode,
    pub message: String,
    /// Stable pipeline stage for machine-readable diagnostics.
    pub phase: &'static str,
    /// Independent extractor failures in deterministic alias order.
    pub diagnostics: Vec<ExtractorDiagnostic>,
}

#[derive(Debug, serde::Serialize)]
pub struct ExtractorDiagnostic {
    pub extractor: String,
    pub message: String,
    /// Dotted path in siv/runtime.toml for extractor timeouts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_key: Option<String>,
}

impl RunProjectError {
    pub(crate) fn loading_error(message: impl ToString) -> Self {
        Self::at("project_loading", message)
    }

    pub(crate) fn error(message: impl ToString) -> Self {
        Self::at("evaluation", message)
    }

    fn at(phase: &'static str, message: impl ToString) -> Self {
        Self {
            phase,
            diagnostics: Vec::new(),
            exit_code: ExitCode::Error,
            message: message.to_string(),
        }
    }
}

/// Runs the whole static pipeline for one project and returns its Guarantee Report.
///
/// `report.exit_code` is the exit code `siv run` terminates with. Diagnostics that are not part
/// of the report (a Back-end whose certification artifact is stale, a notice that the Fact Store
/// schema was rebuilt) go to stderr.
pub fn run_project(opts: &RunOptions) -> Result<GuaranteeReport, RunProjectError> {
    run_project_detailed(opts).map(|(report, _)| report)
}

/// [`run_project`], plus the baseline facts of the run that `siv baseline freeze|prune` need
/// (loaded baseline files, rule params hashes, which rules were conclusive).
pub fn run_project_detailed(
    opts: &RunOptions,
) -> Result<(GuaranteeReport, BaselineState), RunProjectError> {
    run_project_inner(opts, false)
}

/// Run with the same verdict semantics, including monotonic timings in the report.
pub fn run_project_profiled(opts: &RunOptions) -> Result<GuaranteeReport, RunProjectError> {
    run_project_inner(opts, true).map(|(report, _)| report)
}

fn run_project_inner(
    opts: &RunOptions,
    profile: bool,
) -> Result<(GuaranteeReport, BaselineState), RunProjectError> {
    let mut timings = Timings::new();
    timings.detailed = profile;
    if opts.staged && opts.invalidate_cache {
        return Err(RunProjectError::at(
            "arguments",
            "--staged cannot invalidate the working tree cache",
        ));
    }
    let snapshot_error = |e: std::io::Error| RunProjectError::at("snapshot", e);
    let mut staged = opts
        .staged
        .then(|| SnapshotCandidate::staged(&opts.project_root))
        .transpose()
        .map_err(snapshot_error)?;
    let project_root = staged
        .as_ref()
        .map(SnapshotCandidate::candidate)
        .unwrap_or(&opts.project_root)
        .to_owned();
    let project_root = project_root.as_path();
    let snapshot_repo = staged
        .as_ref()
        .and_then(SnapshotCandidate::staged_repository);
    let project = siv_pkg::loader::load_project_with_cache(
        project_root,
        project_root,
        snapshot_repo.as_deref(),
    )
    .map_err(|err| {
        if matches!(&err, PkgError::SnapshotDependency(_)) {
            return RunProjectError::at("snapshot", err);
        }
        let exit_code = match &err {
            PkgError::BinderConflict { .. }
            | PkgError::ImportCycle { .. }
            | PkgError::UnknownOverrideTarget { .. } => ExitCode::Fail,
            _ => ExitCode::Error,
        };
        RunProjectError {
            exit_code,
            ..RunProjectError::loading_error(err)
        }
    })?;

    if opts.staged && !project.ingest_schemas.is_empty() {
        return Err(RunProjectError::at(
            "snapshot",
            "--staged cannot reproduce local manual ingest data. Use an automatic producer or run against the working tree",
        ));
    }
    let roots = if paired::configured(&project) {
        let default = project
            .runtime
            .temporal
            .as_ref()
            .map(|cfg| cfg.against.as_str());
        let against = opts.against.as_deref().or(default).ok_or_else(|| {
            RunProjectError::at(
                "snapshot",
                "temporal extraction requires --against <revision> or [temporal] against in siv/runtime.toml",
            )
        })?;
        Some(
            if let Some(candidate) = staged.take() {
                candidate.compare(against)
            } else {
                TemporalSnapshot::prepare(project_root, against, false)
            }
            .map_err(snapshot_error)?,
        )
    } else {
        if opts.against.is_some() {
            return Err(RunProjectError::at(
                "arguments",
                "--against requires a temporal extractor or --govern",
            ));
        }
        None
    };

    let mut evaluation = EvaluationOptions::new(project_root, project_root);
    evaluation.allow_stale = opts.allow_stale;
    evaluation.explain = opts.explain;
    evaluation.l1 = true;
    evaluation.jobs = opts.jobs.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .unwrap_or(std::num::NonZeroUsize::MIN)
            .min(std::num::NonZeroUsize::new(2).unwrap())
    });
    let input = match (snapshot_repo.as_deref(), roots.as_ref()) {
        (Some(repo), roots) => Input::Staged(repo, roots),
        (None, Some(roots)) => Input::Temporal(roots),
        (None, None) => Input::Local,
    };
    let (mut report, baseline, _, _) = run_loaded_project(
        &project,
        &evaluation,
        &opts.project_root,
        input,
        opts.no_cache || opts.staged,
        opts.invalidate_cache,
        &mut timings,
    )?;
    if let Some(candidate) = staged {
        report.snapshots = Some(siv_ir::verdict::SnapshotReport {
            staged_tree: candidate.candidate_tree().map(str::to_owned),
            ..Default::default()
        });
    }
    if profile {
        report.profile = Some(timings.finish(&report));
    }
    Ok((report, baseline))
}

/// Fixture and governance comparisons each use disposable stores.
/// The fixture also excludes the consuming project's debt and exceptions.
#[derive(Clone, Copy)]
pub(crate) enum Input<'a> {
    Local,
    Staged(&'a Path, Option<&'a TemporalSnapshot>),
    Temporal(&'a TemporalSnapshot),
    Governance(&'a Path),
    Fixture {
        scratch: &'a Path,
        previous: Option<&'a Path>,
    },
}

pub(crate) fn run_loaded_project(
    project: &LoadedProject,
    opts: &EvaluationOptions,
    certification_root: &Path,
    input: Input<'_>,
    no_cache: bool,
    invalidate_cache: bool,
    timings: &mut Timings,
) -> Result<(GuaranteeReport, BaselineState, MergedModel, RunEvidence), RunProjectError> {
    let jobs = opts.jobs;
    let project_root = opts.verification_root.as_path();
    let (scratch, roots, indexed_repo) = match input {
        Input::Local => (None, None, None),
        Input::Staged(repo, roots) => (None, roots, Some(repo)),
        Input::Temporal(roots) => (None, Some(roots), None),
        Input::Governance(path) | Input::Fixture { scratch: path, .. } => (Some(path), None, None),
    };
    let staged = indexed_repo.is_some();
    let comparable = matches!(input, Input::Governance(_));
    let fixture = matches!(input, Input::Fixture { .. });
    let project_exceptions = if fixture {
        None
    } else {
        project.exceptions.as_ref()
    };
    let fixture_base = if let Input::Fixture { previous, .. } = input {
        match (paired::configured(project), previous) {
            (true, None) => {
                return Err(RunProjectError::at(
                    "integration",
                    "a temporal extractor requires an explicit [previous_files] table in every integration case",
                ));
            }
            (false, Some(_)) => {
                return Err(RunProjectError::at(
                    "integration",
                    "[previous_files] requires a configured temporal extractor",
                ));
            }
            _ => previous,
        }
    } else {
        None
    };
    if comparable && paired::configured(project) {
        return Err(RunProjectError::at(
            "governance",
            "governance cannot replay temporal producers yet. Run temporal verification independently",
        ));
    }
    // Use the indexed checkout as the verifier cwd for commands that fall
    // back from a package-relative script to a project-relative one.
    let subprocess_tmp = scratch
        .map(|path| path.join("tmp"))
        .or_else(|| indexed_repo.map(|repo| repo.join(".git/siv-tmp")));
    if let Some(path) = &subprocess_tmp {
        std::fs::create_dir(path).map_err(RunProjectError::loading_error)?;
    }

    // Committed baselines (ADR-013): invalid or unknown-schema files fail before any extractor runs.
    let mut baseline_state = if fixture {
        BaselineState::default()
    } else {
        BaselineState {
            files: load_baselines(project_root).map_err(RunProjectError::loading_error)?,
            ..BaselineState::default()
        }
    };

    for (rule, signature) in &project.type_env.rules {
        if signature.temporal {
            if baseline_state.files.contains_key(rule) {
                return Err(RunProjectError::at(
                    "project_loading",
                    format!("temporal rule '{rule}' cannot use baselines"),
                ));
            }
            baseline_state.temporal_rules.insert(rule.clone());
        }
    }
    // Fail closed on misconfigured extractors between siv/deps.toml and siv/runtime.toml (ADR-009 / ADR-012)
    for rt_ext in project.runtime.extractors.keys() {
        if !project.extractors.contains_key(rt_ext) {
            return Err(RunProjectError::loading_error(format!(
                "extractor '{rt_ext}' is configured in siv/runtime.toml but was not found in siv/deps.toml, bundled rulesets, or siv/extractors/"
            )));
        }
    }

    baseline_state
        .check_permission(&project.type_env, comparable && opts.governance_reference)
        .map_err(RunProjectError::loading_error)?;

    // Reject ambiguous extractor aliases that map to the same Fact Store identity (`package.name`)
    // before opening or mutating `.siv/cache/facts.db` (ADR-012 amendment 10).
    project
        .check_extractor_identities()
        .map_err(RunProjectError::loading_error)?;

    // External extractors (git / outside-the-repo path / bundled in such rulesets) never run
    // without an explicit `trusted = true` (ADR-012 amendment 3). Checked here, in the library
    // entry point, before any extractor can spawn.
    project
        .check_extractor_trust()
        .map_err(RunProjectError::loading_error)?;
    // External `formal` subprocess Back-ends similarly require explicit `trusted = true` under
    // `[backends."<ruleset>/<backend_id>"]` in `siv/runtime.toml` (ADR-005).
    project
        .check_backend_trust()
        .map_err(RunProjectError::loading_error)?;

    // Run the full read-only preflight across ALL active extractors (targets, containment,
    // `file_patterns`, executable resolution, scope inventory, file hashing, and direct/indirect
    // overlap checks) before opening, rebuilding, pruning, or mutating `.siv/cache/facts.db`
    // (ADR-012).
    timings.stage("project_loading");
    let mut hashing = Duration::ZERO;
    let mut prepared_extractors = Vec::new();
    let mut failures = Vec::new();
    let mut ordinary = (scratch.is_none() && !project.runtime.extractors.is_empty())
        .then(|| ExtractorPreflight::new(project_root, no_cache));
    for (ext_name, ext_pkg) in &project.extractors {
        if let Some(rt_cfg) = project.runtime.extractors.get(ext_name) {
            let start = Instant::now();
            let schema = ExtractorSchema::new(ext_pkg.schema.clone());
            let prepared = if ext_pkg.manifest.extractor.temporal {
                if let Some(roots) = roots {
                    roots.prepare_extractor(&ext_pkg.root, &ext_pkg.manifest, rt_cfg, &schema)
                } else if let (Some(base), Some(temp)) = (fixture_base, subprocess_tmp.as_deref()) {
                    siv_store::extractor::PreparedTemporal::prepare_integration(
                        (&opts.system_root, base),
                        &ext_pkg.root,
                        &ext_pkg.manifest,
                        rt_cfg,
                        &schema,
                        project_root,
                        temp,
                    )
                } else {
                    return Err(RunProjectError::at(
                        "snapshot",
                        "temporal extraction requires a comparison",
                    ));
                }
                .map(paired::Plan::Both)
            } else {
                let ordinary_plan = if let Some(preflight) = &mut ordinary {
                    preflight.prepare(&ext_pkg.root, &ext_pkg.manifest, rt_cfg)
                } else {
                    prepare_cli_extractor_for_verifier(
                        &ext_pkg.root,
                        &ext_pkg.manifest,
                        rt_cfg,
                        &opts.system_root,
                        no_cache,
                        project_root,
                        opts.path.as_deref(),
                    )
                };
                ordinary_plan.map(|mut plan| {
                    plan.set_schema(schema);
                    if let Some(temp_dir) = &subprocess_tmp {
                        plan.set_temp_dir(temp_dir);
                    }
                    paired::Plan::Current(plan)
                })
            };
            let prepared = match prepared {
                Ok(plan) => plan,
                Err(error) => {
                    failures.push(extractor_diagnostic(ext_name, error));
                    continue;
                }
            };
            hashing += prepared.hashing_time();
            prepared_extractors.push((
                start.elapsed(),
                ext_name.as_str(),
                ext_pkg.manifest.package.name.as_str(),
                prepared,
            ));
        }
    }

    drop(ordinary);
    check_extraction_phase("preflight", failures)?;
    timings.preflight(hashing);
    let mut previous = (roots.is_some() || fixture_base.is_some())
        .then(|| paired::Previous::new(roots))
        .transpose()
        .map_err(|e| RunProjectError::at("store_open", e))?;
    let mut store = match scratch {
        Some(dir) => FactStore::open(&evaluation_db_path(dir)),
        None if staged => FactStore::open_temporary(),
        None if no_cache && !invalidate_cache => FactStore::open_uncached_project(project_root),
        None => FactStore::open_project(project_root),
    }
    .map_err(|err| RunProjectError::at("store_open", err))?;

    // Check read-only for exact `(extractor_id, scope_key)` collisions between manual
    // (`siv ingest`) entries and either active or removed automatic extractors BEFORE spawning
    // any extractor or pruning any row (ADR-012 amendment 11).
    let active_extractor_ids: Vec<&str> = project
        .runtime
        .extractors
        .keys()
        .filter_map(|k| project.extractors.get(k))
        .map(|pkg| pkg.manifest.package.name.as_str())
        .collect();
    let mut failures = Vec::new();
    for (_, ext_name, pkg_name, prepared) in &prepared_extractors {
        let active_scopes = prepared.active_scope_keys();
        if let Err(err) = store.check_automatic_manual_collisions(pkg_name, &active_scopes) {
            failures.push(extractor_diagnostic(ext_name, err));
        }
    }
    check_extraction_phase("store_open", failures)?;
    store
        .check_unconfigured_manual_collisions(&active_extractor_ids)
        .map_err(|err| RunProjectError::at("store_open", err))?;

    // Clear only after *all* targets, commands and manual-scope collisions are checked.
    // open_project has migrated legacy manual inputs out of the disposable cache.
    if invalidate_cache {
        store
            .clear_all()
            .map_err(|err| RunProjectError::at("store_open", err))?;
        if no_cache {
            drop(store);
            store = FactStore::open_uncached_project(project_root)
                .map_err(|err| RunProjectError::at("store_open", err))?;
        }
    }

    timings.stage("store_open");
    // Keep extraction failures ahead of model errors. A malformed model
    // never starts a speculative solver and is returned after extraction.
    // Collect rule & opaque declarations, metadata, and any custom Back-ends from packages
    let mut all_rules: Vec<RuleDecl> = Vec::new();
    let mut all_opaques: Vec<OpaqueRuleDecl> = Vec::new();
    let mut meta_map: BTreeMap<String, InvariantMeta> = BTreeMap::new();
    let mut custom_backends: BTreeMap<String, Vec<ConfiguredBackend<'_>>> = BTreeMap::new();
    for (dependency, rs) in &project.rulesets {
        // Discover evidence once per package, only when a custom tier can be used.
        let evidence = std::cell::OnceCell::new();
        for lb in &rs.backends {
            if matches!(lb.manifest.execution, BackendExecution::Declarative) {
                continue;
            }
            let evidence = evidence.get_or_init(|| {
                siv_pkg::loader::ScenarioSuite::load(&rs.root)
                    .and_then(|suite| {
                        // An older producer could certify an invalid suite. A
                        // matching digest alone cannot restore that tier.
                        suite.parse_current()?;
                        Ok(CertificationEvidence::new(
                            &suite,
                            project.runtime.solver.default_scope,
                            L2_MODELS_PER_POLARITY,
                        ))
                    })
                    .map_err(|err| err.to_string())
            });
            custom_backends
                .entry(lb.manifest.rule.clone())
                .or_default()
                .push(ConfiguredBackend {
                    certification_root,
                    backend: lb,
                    evidence: evidence.clone(),
                    key: None,
                    cached: None,
                });
        }
        for f in &rs.files {
            for d in &f.declarations {
                match d {
                    Declaration::Rule(r) => {
                        let name = r.name.as_dotted();
                        meta_map.insert(
                            name.clone(),
                            InvariantMeta {
                                rule: name,
                                summary: r.summary.clone(),
                                docs: r.docs.clone(),
                                docs_package: siv_pkg::package_doc_path(&r.docs)
                                    .map(|_| dependency.clone()),
                                opaque: false,
                            },
                        );
                        all_rules.push(r.clone());
                    }
                    Declaration::OpaqueRule(o) => {
                        let name = o.name.as_dotted();
                        meta_map.insert(
                            name.clone(),
                            InvariantMeta {
                                rule: name,
                                summary: o.summary.clone(),
                                docs: o.docs.clone(),
                                docs_package: siv_pkg::package_doc_path(&o.docs)
                                    .map(|_| dependency.clone()),
                                opaque: true,
                            },
                        );
                        all_opaques.push(o.clone());
                    }
                    _ => {}
                }
            }
        }
    }

    let merged = merge_l1_project(
        &project.type_env,
        &all_rules,
        &all_opaques,
        project.ruleset.as_ref(),
        &project.resolved_binder,
        project_exceptions,
    )
    .map_err(|err| RunProjectError::at("model_merge", err))
    .and_then(|mut model| {
        if model.has_temporal_rules() && previous.is_none() {
            return Err(RunProjectError::at(
                "model_merge",
                "active temporal rules require a temporal producer and two validated snapshots",
            ));
        }
        attribution::check_supply(project, &mut model)
            .map_err(|err| RunProjectError::at("model_merge", err))?;
        Ok(model)
    });
    timings.stage("model_merge");
    let l1_plan = merged.as_ref().ok().filter(|_| opts.l1).map(|model| {
        prepare_l1(
            model,
            &project.runtime.solver,
            timings,
            (!no_cache && !comparable).then_some(&store),
            opts,
            subprocess_tmp.as_deref(),
        )
    });
    if l1_plan.is_some() {
        timings.prepared_l1();
    }

    // Run configured external CLI extractors (per-extractor atomic commits via `replace_scopes_and_prune`)
    let mut selections = BTreeMap::new();
    let mut failures = Vec::new();
    let (aliases, mut plans): (Vec<_>, Vec<_>) = prepared_extractors
        .into_iter()
        .map(|(preflight, name, _, prepared)| ((preflight, name), (name, prepared)))
        .unzip();
    // Do not reduce the width of any extractor batch for the solver.
    // Only a partial last batch has a spare slot. A one-job run, a hit
    // or an exact number of batches keeps the serial L1 path.
    let mut early_l1 = None;
    let tail_size = plans.len() % jobs.get();
    let tail = if matches!(l1_plan, Some(L1Plan::Check { .. })) && tail_size != 0 {
        plans.split_off(plans.len() - tail_size)
    } else {
        Vec::new()
    };
    let mut extract = |plans| {
        paired::execute_batch(
            plans,
            project,
            &mut store,
            previous.as_mut(),
            no_cache,
            jobs,
        )
    };
    let mut results = extract(plans);
    if let (Ok(model), Some(L1Plan::Check { cfg, .. })) = (&merged, &l1_plan)
        && !tail.is_empty()
        && !results
            .iter()
            .any(|r| r.as_ref().is_err_and(|e| e.is_store_wide()))
    {
        let queries = timings.detailed.then_some(&mut timings.solver_queries);
        let (batch, completed) = std::thread::scope(|scope| {
            // If an earlier producer failed, still collect independent
            // extraction failures but skip the speculative solver.
            let worker = if results.iter().all(|r| r.is_ok()) {
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        let start = Instant::now();
                        let report = solve_l1(model, cfg, queries);
                        (start, Instant::now(), report)
                    })
                    .ok()
            } else {
                None
            };
            let results = extract(tail);
            let extracted = Instant::now();
            let completed = worker.map(|worker| {
                let (start, end, report) = worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                (start, end, extracted, report)
            });
            (results, completed)
        });
        if let Some((start, end, extracted, report)) = completed {
            timings.parallel_l1(start, end, extracted);
            early_l1 = Some(report);
        }
        results.extend(batch);
    }
    for ((preflight, ext_name), result) in aliases.into_iter().zip(results) {
        let (mut stats, elapsed) = match result {
            Ok(stats) => stats,
            Err(err) => {
                failures.push(extractor_diagnostic(ext_name, err));
                continue;
            }
        };
        selections.insert(ext_name, std::mem::take(&mut stats.targets));
        timings.extractors.push((stats, preflight + elapsed));
    }

    // Failed producers may still have rows from an earlier run. Never bind
    // those rows or infer that an exception is unused from a partial run.
    check_extraction_phase("extraction", failures)?;

    // Prune stale facts from CLI extractors that are no longer configured in runtime.toml
    // after active extractors succeed (preserving manual `siv ingest` scopes).
    store
        .prune_unconfigured_extractors(&active_extractor_ids)
        .map_err(|err| RunProjectError::at("extraction", err))?;

    timings.stage("extraction");
    let merged = merged?;
    let opaque_subjects = merged
        .opaque_rules
        .iter()
        .map(|name| RuleSubject::opaque(&merged.env, name))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| RunProjectError::at("model_merge", err))?;
    timings.binding.start(timings.detailed);
    let mut exceptions = Exceptions::new(&merged, project_exceptions);
    let execution = FormalEnvironment {
        verification_root: &opts.verification_root,
        system_root: &opts.system_root,
        scratch: subprocess_tmp.as_deref(),
        path: opts.path.as_deref(),
    };
    // A verifier-local launch changes program/argument resolution, cwd, PATH,
    // and child environment. Reuse is restricted to the ordinary project.
    let reuse_enabled = !no_cache
        && previous.is_none() // Dual-snapshot verification needs both sets of facts and their pairing.
        && !comparable
        && execution.scratch.is_none()
        && opts.verification_root == project.root
        && opts.system_root == project.root
        && opts.path.is_none();
    let mut reuse = if reuse_enabled {
        crate::reuse::Reuse::prepare(
            &store,
            project,
            &merged,
            &meta_map,
            opts.explain.then_some((&exceptions, &baseline_state)),
            timings.detailed.then_some(&mut timings.cache_misses),
        )
    } else {
        None
    };
    if timings.detailed && reuse_enabled {
        timings.cache_miss_default = if reuse.is_none() {
            CacheReason::Unavailable
        } else if invalidate_cache {
            CacheReason::Invalidated
        } else {
            CacheReason::NoValidEntry
        };
    }
    // Every uncached opaque backend needs a live projection. Keep hits
    // even if another backend must execute (for example, a dynamic check).
    let mut all_cached = true;
    if let Some(cache) = &mut reuse {
        for &subject in &opaque_subjects {
            let op = subject.name();
            let Some(backends) = custom_backends.get_mut(op) else {
                all_cached = false;
                continue;
            };
            for b in backends {
                b.key = b
                    .evidence
                    .as_ref()
                    .ok()
                    .and_then(|e| cache.opaque_key(project, b.backend, e, subject));
                b.cached = b
                    .key
                    .as_ref()
                    .and_then(|key| cache.get_opaque(key, &b.backend.manifest));
                all_cached &= b.cached.is_some();
            }
        }
        timings.binding.mark("fact_fingerprints");
    }
    let saved_projection = reuse
        .as_ref()
        .filter(|_| all_cached)
        .and_then(|c| c.projection());
    let proj = if let Some(summary) = saved_projection {
        timings.projection_skipped = true;
        summary
    } else {
        let projection = project_binder(
            &mut store,
            &project.type_env,
            &project.resolved_binder,
            comparable,
            Some(project),
            &mut timings.binding,
        )
        .map_err(|err| RunProjectError::at("binding", err))?;
        if let Some(cache) = &mut reuse {
            cache.projected(
                &projection,
                timings.detailed.then_some(&mut timings.cache_misses),
            );
            if !projection.data_quality_errors.is_empty() {
                for (name, backends) in &mut custom_backends {
                    for b in backends {
                        if timings.detailed && b.cached.is_some() {
                            timings
                                .cache_misses
                                .insert(name.clone(), CacheReason::ProjectionInvalid);
                        }
                        b.cached = None;
                    }
                }
            }
        }
        projection
    };
    let snapshots = previous
        .map(|prior| prior.link(&mut store, project))
        .transpose()?;
    let mut evidence = RunEvidence::default();
    if comparable {
        RunEvidence::initialize(store.connection(), &baseline_state)
            .map_err(RunProjectError::error)?;
    }

    timings.stage("binding");
    // Evaluate all active declarative rules + any attached WASM/formal Back-ends
    let mut metas = Vec::new();
    let mut backend_verdicts = Vec::new();
    let mut covered_dq_mms: HashSet<String> = HashSet::new();
    for rule in &merged.rules {
        let mut timer = RuleTiming::start();
        let meta = meta_map.get(&rule.name).cloned().unwrap_or(InvariantMeta {
            rule: rule.name.clone(),
            summary: String::new(),
            docs: String::new(),
            docs_package: None,
            opaque: false,
        });
        if let Some(dq_bv) =
            data_quality_verdict_for_rule(&rule.name, &rule.metamodels, &proj.data_quality_errors)
        {
            for mm in &rule.metamodels {
                covered_dq_mms.insert(mm.clone());
            }
            if comparable {
                record_unavailable_backends(&mut evidence, &dq_bv, &custom_backends, true);
            }
            backend_verdicts.push(dq_bv);
            metas.push(meta);
            timer.finish(timings);
            continue;
        }
        let start = Instant::now();
        timer.sql.start(timings.detailed);
        let raw = if let Some(saved) = reuse.as_ref().and_then(|c| c.get(&rule.name)) {
            timer.cache_hit = true;
            saved
        } else {
            let fresh = eval_declarative_evidence(
                store.connection(),
                &merged,
                rule,
                &meta.summary,
                &mut timer.sql,
                opts.explain.then_some((&exceptions, &baseline_state)),
            )
            .map_err(RunProjectError::error)?;
            if let Some(cache) = &mut reuse {
                cache.observe(rule, &fresh);
            }
            fresh
        };
        timer.backends.push(start.elapsed());
        let declarative = exceptions
            .declarative(
                store.connection(),
                comparable.then_some(&mut evidence),
                &merged,
                raw,
            )
            .map_err(RunProjectError::error)?;
        backend_verdicts.push(declarative);
        metas.push(meta);
        timer.finish(timings);
    }
    for &subject in &opaque_subjects {
        let op = subject.name();
        let mut timer = RuleTiming::start();
        if let Some(meta) = meta_map.get(op) {
            metas.push(meta.clone());
        }
        let mms = subject.metamodels();
        if let Some(dq_bv) = data_quality_verdict_for_rule(op, mms, &proj.data_quality_errors) {
            for mm in mms {
                covered_dq_mms.insert(mm.clone());
            }
            if comparable {
                record_unavailable_backends(&mut evidence, &dq_bv, &custom_backends, false);
            }
            backend_verdicts.push(dq_bv);
            timer.finish(timings);
            continue;
        }
        let custom = custom_backends.get(op).map_or_else(Vec::new, |lbs| {
            run_custom_backends(execution, &store, lbs, subject)
        });
        if comparable && custom.is_empty() {
            evidence.unavailable(
                op,
                "opaque",
                "active opaque rule has no backend".to_string(),
            );
        }
        if timings.detailed && reuse_enabled && !custom.is_empty() {
            let configured = &custom_backends[op];
            if configured.iter().any(|b| !b.backend.manifest.cacheable) {
                timings
                    .cache_misses
                    .insert(op.to_owned(), CacheReason::BackendNotCacheable);
            } else if configured.iter().any(|b| b.key.is_none()) {
                timings
                    .cache_misses
                    .insert(op.to_owned(), CacheReason::Unavailable);
            }
        }
        timer.cache_hit = !custom.is_empty();
        for (i, (backend, elapsed)) in custom.into_iter().enumerate() {
            let configured = &custom_backends[op][i];
            timer.cache_hit &= configured.cached.is_some();
            // Only publish raw conclusive evidence. Recheck file and runtime
            // identities after execution, before applying project policy.
            if configured.cached.is_none()
                && let (Some(cache), Some(key), Ok(evidence)) =
                    (&mut reuse, &configured.key, &configured.evidence)
                && cache
                    .opaque_key(project, configured.backend, evidence, subject)
                    .as_ref()
                    == Some(key)
            {
                cache.observe_opaque(key, &configured.backend.manifest, &backend);
            }
            timer.backends.push(elapsed);
            let backend = exceptions
                .external(
                    store.connection(),
                    comparable.then_some(&mut evidence),
                    backend,
                )
                .map_err(RunProjectError::error)?;
            backend_verdicts.push(backend);
        }
        timer.finish(timings);
    }
    timings.stage("evaluation");

    // Collect projected data-quality errors on metamodels with no active rule as report diagnostics
    // (always print the full GuaranteeReport for active rules, while still failing closed with exit 3).
    let uncovered_dq: Vec<_> = proj
        .data_quality_errors
        .iter()
        .filter(|g| {
            g.canonical_type
                .split('.')
                .next()
                .map(|mm| !covered_dq_mms.contains(mm))
                .unwrap_or(true)
        })
        .cloned()
        .collect();

    // Raw fingerprints were recorded before exceptions. The baseline ratchet sees the remaining failures.
    for rule in &merged.rules {
        baseline_state.active_rules.insert(rule.name.clone());
        baseline_state
            .params_hashes
            .insert(rule.name.clone(), params_hash(&rule.params));
    }
    for op in &merged.opaque_rules {
        baseline_state.active_rules.insert(op.clone());
        baseline_state
            .params_hashes
            .insert(op.clone(), params_hash(&BTreeMap::new()));
    }

    let mut consolidated = aggregate_verdicts(&metas, &backend_verdicts);
    let exempted_violations = apply_baselines(
        &mut consolidated,
        &backend_verdicts,
        &mut baseline_state,
        opts.allow_stale,
        &exceptions.exempted,
    );
    let summary = exceptions.summarize(&baseline_state.conclusive);
    for verdict in &mut consolidated {
        if summary
            .stale
            .iter()
            .any(|exception| exception.rule == verdict.rule)
            && matches!(
                verdict.status,
                VerdictStatus::Pass | VerdictStatus::Baselined
            )
        {
            verdict.status = VerdictStatus::Fail;
        }
    }
    let baseline_warnings = baseline_state.warnings();
    for warning in &baseline_warnings {
        eprintln!("warning: {warning}");
    }

    // Extractors that ran, their declared blind spots, and which rules they can affect.
    let counts =
        attribution::report_counts(&store).map_err(|err| RunProjectError::at("reporting", err))?;
    let mut extractor_reports = Vec::new();
    for (ext_name, ext_pkg) in &project.extractors {
        if !project.runtime.extractors.contains_key(ext_name) {
            continue;
        }
        let package = ext_pkg.manifest.package.name.clone();
        let (entities, relations) = counts.get(&package).copied().unwrap_or_default();
        extractor_reports.push(ExtractorReport {
            targets: selections
                .remove(ext_name.as_str())
                .expect("configured extractor ran"),
            name: ext_name.clone(),
            package: package.clone(),
            version: ext_pkg.manifest.package.version.clone(),
            entities,
            relations,
            blind_spots: ext_pkg.manifest.extractor.blind_spots.clone(),
        });
    }
    let fed = attribution::fed_metamodels(project, &merged);
    let rule_metamodels: BTreeMap<&str, &[String]> = merged
        .rules
        .iter()
        .map(|r| (r.name.as_str(), r.metamodels.as_slice()))
        .chain(
            opaque_subjects
                .iter()
                .map(|subject| (subject.name(), subject.metamodels())),
        )
        .collect();
    for v in &mut consolidated {
        let mms = rule_metamodels.get(v.rule.as_str()).copied().unwrap_or(&[]);
        v.extractors = extractor_reports
            .iter()
            .filter(|er| {
                fed.get(&er.package)
                    .is_some_and(|set| mms.iter().any(|m| set.contains(m)))
            })
            .map(|er| er.name.clone())
            .collect();
    }

    let project_name = project
        .ruleset
        .as_ref()
        .map(|r| r.name.clone())
        .unwrap_or_else(|| project.resolved_binder.name.clone());
    let (mut report, _) = build_guarantee_report(
        project_name,
        consolidated,
        merged.opaque_rules.clone(),
        proj.unclassified,
    );
    report.projection_skipped = timings.projection_skipped;
    // Keep per-backend provenance even for a partial opaque rule hit.
    for (verdict, timer) in report.verdicts.iter_mut().zip(&timings.rules) {
        if let Some(configured) = custom_backends.get(&verdict.rule) {
            for (backend, b) in verdict.backends.iter_mut().zip(configured) {
                backend.cache_hit =
                    b.cached.is_some() && b.backend.manifest.id == backend.backend_id;
            }
        } else if timer.cache_hit {
            for backend in &mut verdict.backends {
                backend.cache_hit = true;
            }
        }
    }
    report.snapshots = snapshots;
    report.unbound_relations = proj.unbound_relations;
    report.baseline_warnings = baseline_warnings;
    report.stale_exceptions = summary.stale;
    report.undetermined_exception_rules = summary.undetermined_rules;
    report.exception_usage = summary.usage;
    report.exempted_violations = exempted_violations;
    report.exempted_findings = exceptions.exempted;
    report.extractors = extractor_reports;
    timings.stage("reporting");
    if let Some(plan) = l1_plan {
        let l1 = match plan {
            L1Plan::Ready(report) => report,
            L1Plan::Check { cfg, entry } => {
                let report = early_l1.unwrap_or_else(|| {
                    let queries = timings.detailed.then_some(&mut timings.solver_queries);
                    solve_l1(&merged, &cfg, queries)
                });
                // The caller alone owns SQLite. As before, no new success
                // marker survives an aborted extraction or projection.
                if report.status == L1State::Pass
                    && report.findings.is_empty()
                    && let Some(entry) = entry
                {
                    entry.save_if_unchanged(&store, &cfg);
                }
                report
            }
        };
        match l1.status {
            L1State::Error => report.exit_code = ExitCode::Error,
            L1State::Fail if report.exit_code != ExitCode::Error => {
                report.exit_code = ExitCode::Fail;
            }
            _ => {}
        }
        report.l1 = l1;
        timings.stage("l1");
    }
    if !uncovered_dq.is_empty() {
        if comparable {
            evidence.diagnostics.push(
                "projection data-quality errors could not be attributed to a rule".to_string(),
            );
        }
        report.errors += uncovered_dq.len();
        report.data_quality_unattributed = uncovered_dq;
        report.exit_code = ExitCode::Error;
    }
    if let Some(cache) = reuse
        && report.l1.status == L1State::Pass
        && matches!(report.exit_code, ExitCode::Pass | ExitCode::Fail)
    {
        cache.save(&store);
    }
    Ok((report, baseline_state, merged, evidence))
}

enum L1Plan {
    Ready(L1Report),
    Check {
        cfg: SolverConfig,
        entry: Option<crate::l1_cache::Entry>,
    },
}

fn prepare_l1(
    merged: &MergedModel,
    solver: &siv_ir::manifest::SolverRuntimeConfig,
    timings: &mut Timings,
    cache: Option<&FactStore>,
    opts: &EvaluationOptions,
    scratch: Option<&Path>,
) -> L1Plan {
    let mut cfg = match SolverConfig::for_project(&opts.verification_root, solver) {
        Ok(cfg) => cfg,
        Err(e) => {
            return L1Plan::Ready(L1Report {
                status: L1State::Error,
                reason: Some(e.to_string()),
                ..L1Report::default()
            });
        }
    };
    if let Some(scratch) = scratch {
        let environment = FormalEnvironment {
            verification_root: &opts.verification_root,
            system_root: &opts.system_root,
            scratch: Some(scratch),
            path: opts.path.as_deref(),
        };
        // Resolve under this verifier's PATH. A bare solver name must not
        // implicitly launch a same-named file at the root of the checkout.
        match environment.resolve_with_policy(cfg.binary.into()) {
            Ok(program) => cfg.binary = program.to_string_lossy().into_owned(),
            Err(e) => {
                return L1Plan::Ready(L1Report {
                    status: L1State::Error,
                    reason: Some(format!("could not resolve L1 solver: {e}")),
                    ..L1Report::default()
                });
            }
        }
    }
    let entry = cache.and_then(|_| crate::l1_cache::Entry::prepare(merged, &cfg));
    if entry
        .as_ref()
        .zip(cache)
        .is_some_and(|(e, store)| e.matches(store))
    {
        timings.l1_cache_hit = true;
        return L1Plan::Ready(L1Report {
            status: L1State::Pass,
            cache_hit: true,
            scope: Some(cfg.scope),
            rules_checked: Some(merged.rules.len()),
            ..L1Report::default()
        });
    }
    L1Plan::Check { cfg, entry }
}

/// Analyze only the merged logical model. Cache access stays on the caller.
fn solve_l1(
    merged: &MergedModel,
    cfg: &SolverConfig,
    queries: Option<&mut Vec<siv_ir::profile::SolverQueryProfile>>,
) -> L1Report {
    match analyze_runtime_l1(merged, cfg, queries) {
        Ok(analysis) => {
            let findings: Vec<L1Finding> = analysis
                .findings
                .iter()
                .map(|f| L1Finding {
                    kind: serde_json::to_value(f.kind)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default(),
                    severity: match f.severity {
                        FindingSeverity::Fail => L1Severity::Fail,
                        FindingSeverity::Warn => L1Severity::Warn,
                        FindingSeverity::Error => L1Severity::Error,
                    },
                    subject: f.subject.clone(),
                    message: f.message.clone(),
                    unsat_core: f.unsat_core.clone(),
                })
                .collect();
            let status = if analysis.has_errors() {
                L1State::Error
            } else if findings.iter().any(|f| f.severity == L1Severity::Fail) {
                L1State::Fail
            } else {
                L1State::Pass
            };
            L1Report {
                status,
                cache_hit: false,
                reason: None,
                scope: Some(analysis.scope),
                rules_checked: Some(analysis.rules_checked),
                findings,
            }
        }
        Err(e) => L1Report {
            status: L1State::Error,
            cache_hit: false,
            reason: Some(e.to_string()),
            scope: Some(cfg.scope),
            rules_checked: None,
            findings: Vec::new(),
        },
    }
}

fn record_unavailable_backends(
    evidence: &mut RunEvidence,
    error: &BackendVerdict,
    configured: &BTreeMap<String, Vec<ConfiguredBackend<'_>>>,
    declarative: bool,
) {
    let reason = error.error.as_ref().map_or_else(
        || "projection failed".to_string(),
        |detail| detail.stderr_excerpt.clone(),
    );
    if declarative {
        evidence.unavailable(&error.rule, "declarative", reason.clone());
    }
    let mut has_custom = false;
    for backend in configured.get(&error.rule).into_iter().flatten() {
        evidence.unavailable(&error.rule, &backend.backend.manifest.id, reason.clone());
        has_custom = true;
    }
    if !declarative && !has_custom {
        evidence.unavailable(&error.rule, "opaque", reason);
    }
}

struct ConfiguredBackend<'a> {
    // Only the artifact lookup uses local state. Recompute its key from the
    // verifier snapshot, including the indexed backend and suite when staged.
    certification_root: &'a Path,
    backend: &'a LoadedBackend,
    evidence: Result<CertificationEvidence, String>,
    key: Option<crate::reuse::OpaqueKey>,
    cached: Option<BackendVerdict>,
}

/// Runs every programmatic/formal custom Back-end attached to one rule.
///
/// The L2 tier of each Back-end is never assumed: it is read from the certification artifact
/// written by `siv certify` (`<project>/.siv/cache/l2/<key>.json`) and is `uncertified` when no
/// valid artifact exists for the current Back-end package and rule (ADR-007 / ADR-010).
/// Failing to build a Back-end's input is a technical `ERROR` for that rule (fail closed),
/// never a silently dropped Back-end.
fn run_custom_backends(
    execution: FormalEnvironment<'_>,
    store: &FactStore,
    backends: &[ConfiguredBackend<'_>],
    subject: RuleSubject<'_>,
) -> Vec<(BackendVerdict, Duration)> {
    let mut out = Vec::new();
    for configured in backends {
        let lb = configured.backend;
        let start = Instant::now();
        if let Some(hit) = &configured.cached {
            out.push((hit.clone(), start.elapsed()));
            continue;
        }
        let resolution = match &configured.evidence {
            Ok(evidence) => resolve_backend_tier_in(
                evidence,
                configured.certification_root,
                &lb.dir,
                &lb.manifest,
                subject,
                Some(&execution),
            ),
            Err(err) => TierResolution::uncertified(Some(format!(
                "cannot read L2 scenario evidence for Back-end '{}': {err}",
                lb.manifest.id
            ))),
        };
        if let Some(warning) = &resolution.warning {
            eprintln!("warning: {warning}");
        }
        let tier = resolution.tier;
        let input = match build_least_privilege_input(store.connection(), subject) {
            Ok(i) => i,
            Err(e) => {
                out.push((
                    BackendVerdict {
                        backend_id: lb.manifest.id.clone(),
                        rule: subject.name().to_string(),
                        regime: lb.manifest.regime,
                        l2_tier: tier,
                        status: VerdictStatus::Error,
                        blocking_no_evidence: false,
                        findings: Vec::new(),
                        error: Some(ErrorDetail {
                            kind: ErrorKind::Crash,
                            backend_id: lb.manifest.id.clone(),
                            elapsed_ms: 0,
                            timeout_ms: lb.manifest.timeout_ms,
                            stderr_excerpt: format!(
                                "failed to build least-privilege input for rule '{}': {e}",
                                subject.name()
                            ),
                        }),
                        blind_spots: lb.manifest.blind_spots.clone(),
                        entities_evaluated: None,
                        coverage_kind: siv_ir::verdict::CoverageKind::Unknown,
                    },
                    start.elapsed(),
                ));
                continue;
            }
        };
        let verdict = match &lb.manifest.execution {
            BackendExecution::Programmatic { .. } => match execution.scratch {
                Some(scratch) => run_wasm_backend_with(
                    &lb.dir,
                    &lb.manifest,
                    &input,
                    tier,
                    &WasmRunOptions {
                        module_cache_dir: Some(scratch.join("wasm")),
                    },
                ),
                None => run_wasm_backend(&lb.dir, &lb.manifest, &input, tier),
            },
            BackendExecution::Formal { .. } => {
                run_formal_backend_in(&lb.dir, &lb.manifest, &input, tier, Some(execution))
            }
            BackendExecution::Declarative => continue,
        };
        out.push((verdict, start.elapsed()));
    }
    out
}

fn extractor_diagnostic(alias: &str, error: siv_store::StoreError) -> ExtractorDiagnostic {
    // Preserve a copyable TOML key, including aliases containing dots or slashes.
    let key = if !alias.is_empty()
        && alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        alias.to_owned()
    } else {
        serde_json::Value::from(alias).to_string()
    };
    let timeout_key = matches!(error, siv_store::StoreError::ExtractorTimeout { .. })
        .then(|| format!("extractors.{key}.timeout_ms"));
    let mut message = format!("[extractors.{key}] {error}");
    if let Some(path) = &timeout_key {
        message.push_str(&format!(". Check {path} in siv/runtime.toml"));
    }
    ExtractorDiagnostic {
        extractor: alias.to_owned(),
        message,
        timeout_key,
    }
}

fn check_extraction_phase(
    phase: &'static str,
    diagnostics: Vec<ExtractorDiagnostic>,
) -> Result<(), RunProjectError> {
    if diagnostics.is_empty() {
        return Ok(());
    }
    let message = diagnostics
        .iter()
        .map(|d| d.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Err(RunProjectError {
        phase,
        exit_code: ExitCode::Error,
        message,
        diagnostics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use siv_ir::manifest::BackendManifest;
    use siv_ir::verdict::{L2Tier, Regime};
    use std::fs;

    #[test]
    fn timeout_uses_the_runtime_alias_as_a_single_toml_key() {
        let diagnostic = extractor_diagnostic(
            "bundle/a.b",
            siv_store::StoreError::ExtractorTimeout {
                extractor: "package-name".into(),
                timeout_ms: 10,
            },
        );
        let key = r#"extractors."bundle/a.b".timeout_ms"#;
        assert_eq!(diagnostic.timeout_key.as_deref(), Some(key));
        assert!(diagnostic.message.contains(key));
        assert!(diagnostic.message.contains("package-name"));
    }

    #[test]
    fn unbuildable_backend_input_is_an_error_verdict_not_a_dropped_backend() {
        // A store that was never projected has no `mm_*` tables: building the input fails.
        let store = FactStore::open_in_memory().unwrap();
        let tmp = std::env::temp_dir().join(format!("siv_cli_unit_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let lb = LoadedBackend {
            dir: tmp.clone(),
            manifest: BackendManifest {
                cacheable: false,
                id: "b".into(),
                rule: "p.opaque".into(),
                execution: BackendExecution::Formal {
                    command: vec!["true".into()],
                },
                regime: Regime::ExactStatic,
                blind_spots: Vec::new(),
                timeout_ms: 1000,
                memory_limit_mb: None,
            },
        };
        let file = siv_lang::parse_file(
            "opaque.siv",
            r#"metamodel M { entity Item {} }
               opaque rule p.opaque on M { summary "s" reason "r" docs "d" }"#,
        )
        .unwrap();
        let env = siv_lang::typecheck_files(&[file]).unwrap();
        let verdicts = run_custom_backends(
            FormalEnvironment::project(&tmp),
            &store,
            &[ConfiguredBackend {
                certification_root: &tmp,
                backend: &lb,
                evidence: Err("unavailable".into()),
                key: None,
                cached: None,
            }],
            RuleSubject::opaque(&env, "p.opaque").unwrap(),
        );
        assert_eq!(verdicts.len(), 1, "the only backend must not be dropped");
        assert_eq!(verdicts[0].0.status, VerdictStatus::Error);
        assert_eq!(verdicts[0].0.l2_tier, L2Tier::Uncertified);
        let err = verdicts[0].0.error.as_ref().unwrap();
        assert_eq!(err.kind, ErrorKind::Crash);
        assert!(err.stderr_excerpt.contains("least-privilege input"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
