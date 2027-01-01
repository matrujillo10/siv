//! Library entry point of `siv run`: load the project, ingest/extract facts, project them through
//! the Binder, evaluate every rule (declarative + custom Back-ends) and aggregate the Guarantee
//! Report. The CLI is a thin wrapper around [`run_project`]; embedders and tests call it directly.

use crate::aggregator::{
    InvariantMeta, aggregate_verdicts, apply_strict_coverage, build_guarantee_report,
};
use crate::attribution;
use crate::backend_input::build_least_privilege_input;
use crate::baseline::{BaselineState, apply_baselines, load_baselines, params_hash};
use crate::certification::{RuleSubject, resolve_backend_tier_in};
use crate::declarative::eval_declarative_evidence;
use crate::evidence::{EvaluationOptions, RunEvidence, evaluation_db_path};
use crate::formal::{FormalEnvironment, run_formal_backend_in};
use crate::profile::{RuleTiming, Timings};
use crate::projector::{data_quality_verdict_for_rule, project_binder};
use crate::tolerances::{EntityExemptions, Exceptions};
use crate::wasm::{WasmRunOptions, run_wasm_backend, run_wasm_backend_with};
use siv_ir::ast::{Declaration, OpaqueRuleDecl, RuleDecl};
use siv_ir::manifest::BackendExecution;
use siv_ir::verdict::{
    BackendVerdict, ErrorDetail, ErrorKind, ExitCode, ExtractorReport, GuaranteeReport, L1Finding,
    L1Report, L1Severity, L1State, VerdictStatus,
};
use siv_lang::TypeEnv;
use siv_pkg::{LoadedBackend, LoadedProject, PkgError, load_project};
use siv_solver::{
    FindingSeverity, MergedModel, SolverConfig, VerificationLevel,
    analyzer::analyze_model_with_profile, merge_l1_project,
};
use siv_store::{
    ExtractorPreflight, ExtractorSchema, FactStore, execute_prepared_extractor,
    prepare_cli_extractor_for_verifier,
};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use thiserror::Error;

/// Inputs of [`run_project`] (`siv --project <root> run [--no-cache] [--strict-coverage] [--l1]`).
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Consumer project root (the directory containing `siv/deps.toml`).
    pub project_root: PathBuf,
    /// Re-run every extractor instead of trusting the incremental Fact Store cache.
    pub no_cache: bool,
    /// Treat 0-entity / unknown-coverage rules and dangling relation endpoints as blocking `NO_EVIDENCE`.
    pub strict_coverage: bool,
    /// Do not fail a rule because its baseline has stale entries (ADR-013). The entries are
    /// still listed in the report.
    pub allow_stale: bool,
    /// Also run the L1 consistency analysis of the project (Z3, ADR-008) and report its status.
    /// When `false` the report's L1 status is an explicit `not_run`.
    pub l1: bool,
}

impl RunOptions {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            no_cache: false,
            strict_coverage: false,
            allow_stale: false,
            l1: false,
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
    /// Configured extractor alias when a failure belongs to one extractor.
    pub extractor: Option<String>,
}

impl RunProjectError {
    pub(crate) fn loading_error(message: impl ToString) -> Self {
        Self::at("project_loading", message)
    }

    fn error(message: impl ToString) -> Self {
        Self::at("evaluation", message)
    }

    fn at(phase: &'static str, message: impl ToString) -> Self {
        Self {
            phase,
            extractor: None,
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
    let project_root = opts.project_root.as_path();
    let project = load_project(project_root).map_err(|err| {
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

    let mut evaluation = EvaluationOptions::new(project_root, project_root);
    evaluation.strict_coverage = opts.strict_coverage;
    evaluation.allow_stale = opts.allow_stale;
    evaluation.l1 = opts.l1;
    let (mut report, baseline, _, _) =
        run_loaded_project(&project, &evaluation, None, opts.no_cache, &mut timings)?;
    if profile {
        report.profile = Some(timings.finish(&report));
    }
    Ok((report, baseline))
}

pub(crate) fn run_loaded_project(
    project: &LoadedProject,
    opts: &EvaluationOptions,
    scratch: Option<&Path>,
    no_cache: bool,
    timings: &mut Timings,
) -> Result<(GuaranteeReport, BaselineState, MergedModel, RunEvidence), RunProjectError> {
    let project_root = opts.verification_root.as_path();
    let comparable = scratch.is_some();
    let subprocess_tmp = scratch.map(|path| path.join("tmp"));
    if let Some(path) = &subprocess_tmp {
        std::fs::create_dir(path).map_err(RunProjectError::loading_error)?;
    }

    // Committed baselines (ADR-013): invalid or unknown-schema files fail before any extractor runs.
    let mut baseline_state = BaselineState {
        files: load_baselines(project_root).map_err(RunProjectError::loading_error)?,
        ..BaselineState::default()
    };

    // Fail closed on misconfigured extractors between siv/deps.toml and siv/runtime.toml (ADR-009 / ADR-012)
    for dep_ext in project.deps.extractors.keys() {
        if !project.runtime.extractors.contains_key(dep_ext) {
            return Err(RunProjectError::loading_error(format!(
                "extractor '{dep_ext}' is declared under [extractors] in siv/deps.toml but has no [extractors.{dep_ext}] entry in siv/runtime.toml"
            )));
        }
    }
    for rt_ext in project.runtime.extractors.keys() {
        if !project.extractors.contains_key(rt_ext) {
            return Err(RunProjectError::loading_error(format!(
                "extractor '{rt_ext}' is configured in siv/runtime.toml but was not found in siv/deps.toml, bundled rulesets, or siv/extractors/"
            )));
        }
    }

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
    let mut ordinary = (!comparable && !project.runtime.extractors.is_empty())
        .then(|| ExtractorPreflight::new(project_root, no_cache));
    for (ext_name, ext_pkg) in &project.extractors {
        if let Some(rt_cfg) = project.runtime.extractors.get(ext_name) {
            let start = Instant::now();
            let prepared = if let Some(preflight) = &mut ordinary {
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
            let mut prepared = prepared.map_err(|err| {
                format_extractor_store_error(
                    "preflight",
                    ext_name,
                    &ext_pkg.manifest.package.name,
                    err,
                )
            })?;
            if let Some(schema) = &ext_pkg.schema_file {
                prepared.set_schema(ExtractorSchema::from_file(schema));
            }
            if let Some(temp_dir) = &subprocess_tmp {
                prepared.set_temp_dir(temp_dir);
            }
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
    timings.preflight(hashing);
    let mut store = match scratch {
        Some(dir) => FactStore::open(&evaluation_db_path(dir)),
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
    for (_, ext_name, pkg_name, prepared) in &prepared_extractors {
        let active_scopes = prepared.active_scope_keys();
        store
            .check_automatic_manual_collisions(pkg_name, &active_scopes)
            .map_err(|err| format_extractor_store_error("store_open", ext_name, pkg_name, err))?;
    }
    store
        .check_unconfigured_manual_collisions(&active_extractor_ids)
        .map_err(|err| RunProjectError::at("store_open", err))?;

    // Run configured external CLI extractors (per-extractor atomic commits via `replace_scopes_and_prune`)
    timings.stage("store_open");
    let mut selections = BTreeMap::new();
    for (preflight, ext_name, pkg_name, prepared) in prepared_extractors {
        let start = Instant::now();
        let mut stats = execute_prepared_extractor(prepared, &mut store, no_cache)
            .map_err(|err| format_extractor_store_error("extraction", ext_name, pkg_name, err))?;
        selections.insert(ext_name, std::mem::take(&mut stats.targets));
        timings
            .extractors
            .push((stats, preflight + start.elapsed()));
    }

    // Prune stale facts from CLI extractors that are no longer configured in runtime.toml
    // after active extractors succeed (preserving manual `siv ingest` scopes).
    store
        .prune_unconfigured_extractors(&active_extractor_ids)
        .map_err(|err| RunProjectError::at("extraction", err))?;

    timings.stage("extraction");
    // Collect rule & opaque declarations, metadata, and any custom Back-ends from packages
    let mut all_rules: Vec<RuleDecl> = Vec::new();
    let mut all_opaques: Vec<OpaqueRuleDecl> = Vec::new();
    let mut meta_map: BTreeMap<String, InvariantMeta> = BTreeMap::new();
    let mut custom_backends: BTreeMap<String, Vec<LoadedBackend>> = BTreeMap::new();
    let mut opaque_mms: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rs in project.rulesets.values() {
        for lb in &rs.backends {
            custom_backends
                .entry(lb.manifest.rule.clone())
                .or_default()
                .push(lb.clone());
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
                                opaque: false,
                            },
                        );
                        all_rules.push(r.clone());
                    }
                    Declaration::OpaqueRule(o) => {
                        let name = o.name.as_dotted();
                        opaque_mms.insert(
                            name.clone(),
                            o.metamodels.iter().map(|m| m.as_dotted()).collect(),
                        );
                        meta_map.insert(
                            name.clone(),
                            InvariantMeta {
                                rule: name,
                                summary: o.summary.clone(),
                                docs: o.docs.clone(),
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
        project.exceptions.as_ref(),
    )
    .map_err(|err| RunProjectError::at("model_merge", err))?;

    timings.stage("model_merge");
    timings.binding.start(timings.detailed);
    let proj = project_binder(
        &mut store,
        &project.type_env,
        &project.resolved_binder,
        comparable,
        &mut timings.binding,
    )
    .map_err(|err| RunProjectError::at("binding", err))?;
    let mut evidence = RunEvidence::default();
    let mut exceptions = Exceptions::new(&merged, project.exceptions.as_ref());
    if comparable {
        RunEvidence::initialize(store.connection(), &baseline_state)
            .map_err(RunProjectError::error)?;
        if !proj.dangling_endpoints.is_empty() {
            evidence.diagnostics.push(format!(
                "{} unresolved relation endpoint(s) compromise the comparison",
                proj.dangling_endpoints.len()
            ));
        }
    }

    timings.stage("binding");
    // Evaluate all active declarative rules + any attached WASM/formal Back-ends
    let mut metas = Vec::new();
    let mut backend_verdicts = Vec::new();
    let mut coverage_kinds = BTreeMap::new();
    let mut covered_dq_mms: HashSet<String> = HashSet::new();
    for rule in &merged.rules {
        let mut timer = RuleTiming::start();
        let meta = meta_map.get(&rule.name).cloned().unwrap_or(InvariantMeta {
            rule: rule.name.clone(),
            summary: String::new(),
            docs: String::new(),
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
        let raw = eval_declarative_evidence(
            store.connection(),
            &merged,
            rule,
            &meta.summary,
            &mut timer.sql,
        )
        .map_err(RunProjectError::error)?;
        timer.backends.push(start.elapsed());
        coverage_kinds.insert(rule.name.as_str(), raw.coverage_kind);
        let (declarative, exemptions) = exceptions
            .declarative(
                store.connection(),
                comparable.then_some(&mut evidence),
                &merged,
                raw,
            )
            .map_err(RunProjectError::error)?;
        backend_verdicts.push(declarative);
        if let Some(lbs) = custom_backends.get(&rule.name) {
            for (backend, elapsed) in run_custom_backends(
                opts,
                subprocess_tmp.as_deref(),
                &store,
                lbs,
                RuleSubject::Formal(rule),
                &merged.env,
                &rule.params,
            ) {
                timer.backends.push(elapsed);
                let backend = exceptions
                    .external(
                        store.connection(),
                        comparable.then_some(&mut evidence),
                        backend,
                        &exemptions,
                    )
                    .map_err(RunProjectError::error)?;
                backend_verdicts.push(backend);
            }
        }
        metas.push(meta);
        timer.finish(timings);
    }
    for op in &merged.opaque_rules {
        let mut timer = RuleTiming::start();
        if let Some(meta) = meta_map.get(op) {
            metas.push(meta.clone());
        }
        let mms = opaque_mms.get(op).cloned().unwrap_or_default();
        if let Some(dq_bv) = data_quality_verdict_for_rule(op, &mms, &proj.data_quality_errors) {
            for mm in &mms {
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
            run_custom_backends(
                opts,
                subprocess_tmp.as_deref(),
                &store,
                lbs,
                RuleSubject::Opaque {
                    name: op,
                    metamodels: &mms,
                },
                &merged.env,
                &BTreeMap::new(),
            )
        });
        if comparable && custom.is_empty() {
            evidence.unavailable(
                op,
                "opaque",
                "active opaque rule has no backend".to_string(),
            );
        }
        for (backend, elapsed) in custom {
            timer.backends.push(elapsed);
            let backend = exceptions
                .external(
                    store.connection(),
                    comparable.then_some(&mut evidence),
                    backend,
                    &EntityExemptions::default(),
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
    for v in &mut consolidated {
        // A secondary backend can supply an entity count when the
        // declarative backend had no enumerable domain.
        if let Some(&kind) = coverage_kinds.get(v.rule.as_str())
            && (v.entities_evaluated.is_none()
                || matches!(v.backends.first(), Some(b) if b.entities_evaluated.is_some()))
        {
            v.coverage_kind = kind;
        }
    }
    if opts.strict_coverage {
        apply_strict_coverage(&mut consolidated);
    }
    apply_baselines(
        &mut consolidated,
        &backend_verdicts,
        &mut baseline_state,
        opts.allow_stale,
    );
    let stale_exceptions = if proj.dangling_endpoints.is_empty() {
        exceptions.stale(&baseline_state.conclusive)
    } else {
        Vec::new()
    };
    for verdict in &mut consolidated {
        if stale_exceptions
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
    let facts = attribution::extractor_facts(&store)
        .map_err(|err| RunProjectError::at("reporting", err))?;
    let mut declared: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut extractor_reports = Vec::new();
    for (ext_name, ext_pkg) in &project.extractors {
        if !project.runtime.extractors.contains_key(ext_name) {
            continue;
        }
        let package = ext_pkg.manifest.package.name.clone();
        declared.insert(
            package.clone(),
            attribution::schema_metamodels(ext_pkg.schema_file.as_ref()),
        );
        extractor_reports.push(ExtractorReport {
            targets: selections
                .remove(ext_name.as_str())
                .expect("configured extractor ran"),
            name: ext_name.clone(),
            package: package.clone(),
            version: ext_pkg.manifest.package.version.clone(),
            entities: facts.entity_counts.get(&package).copied().unwrap_or(0),
            relations: facts.relation_counts.get(&package).copied().unwrap_or(0),
            blind_spots: ext_pkg.manifest.extractor.blind_spots.clone(),
        });
    }
    let fed = attribution::fed_metamodels(
        &facts,
        &declared,
        &project.type_env,
        &project.resolved_binder,
    );
    let rule_metamodels: BTreeMap<&str, &[String]> = merged
        .rules
        .iter()
        .map(|r| (r.name.as_str(), r.metamodels.as_slice()))
        .chain(opaque_mms.iter().map(|(n, m)| (n.as_str(), m.as_slice())))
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
    report.dangling_endpoints = proj.dangling_endpoints;
    report.unbound_relations = proj.unbound_relations;
    report.baseline_warnings = baseline_warnings;
    report.stale_exceptions = stale_exceptions;
    report.exempted_findings = exceptions.exempted;
    report.extractors = extractor_reports;
    timings.stage("reporting");
    if opts.l1 {
        let l1 = run_l1(
            &merged,
            &project.runtime.solver,
            timings.detailed.then_some(&mut timings.solver_queries),
            opts,
            subprocess_tmp.as_deref(),
        );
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
    if opts.strict_coverage && !report.dangling_endpoints.is_empty() {
        report.blocking_dangling_endpoints = true;
        if report.exit_code == ExitCode::Pass {
            report.exit_code = ExitCode::NoEvidence;
        }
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
    Ok((report, baseline_state, merged, evidence))
}

/// Runs the L1 analysis (ADR-008) over the merged project model and condenses it into the
/// report's L1 status. A solver failure (missing binary, crash, timeout) is `error`, never a pass.
fn run_l1(
    merged: &MergedModel,
    solver: &siv_ir::manifest::SolverRuntimeConfig,
    queries: Option<&mut Vec<siv_ir::profile::SolverQueryProfile>>,
    opts: &EvaluationOptions,
    scratch: Option<&Path>,
) -> L1Report {
    let mut binary = solver.binary.clone();
    if let Some(scratch) = scratch {
        let environment = FormalEnvironment {
            verification_root: &opts.verification_root,
            system_root: &opts.system_root,
            scratch,
            path: opts.path.as_deref(),
        };
        match environment.resolve_verifier_program(&opts.verification_root, &binary) {
            Ok(program) => binary = program.to_string_lossy().into_owned(),
            Err(e) => {
                return L1Report {
                    status: L1State::Error,
                    reason: Some(format!("could not resolve L1 solver: {e}")),
                    ..L1Report::default()
                };
            }
        }
    }
    let cfg = SolverConfig {
        binary,
        scope: solver.default_scope,
        timeout_ms: solver.timeout_ms,
    };
    match analyze_model_with_profile(merged, VerificationLevel::L1, &cfg, queries) {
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
                reason: None,
                scope: Some(analysis.scope),
                rules_checked: Some(analysis.rules_checked),
                findings,
            }
        }
        Err(e) => L1Report {
            status: L1State::Error,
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
    configured: &BTreeMap<String, Vec<LoadedBackend>>,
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
        if !matches!(backend.manifest.execution, BackendExecution::Declarative) {
            evidence.unavailable(&error.rule, &backend.manifest.id, reason.clone());
            has_custom = true;
        }
    }
    if !declarative && !has_custom {
        evidence.unavailable(&error.rule, "opaque", reason);
    }
}

/// Runs every programmatic/formal custom Back-end attached to one rule.
///
/// The L2 tier of each Back-end is never assumed: it is read from the certification artifact
/// written by `siv test-l2` (`<project>/.siv/cache/l2/<key>.json`) and is `uncertified` when no
/// valid artifact exists for the current Back-end package and rule (ADR-007 / ADR-010).
/// Failing to build a Back-end's input is a technical `ERROR` for that rule (fail closed),
/// never a silently dropped Back-end.
fn run_custom_backends(
    opts: &EvaluationOptions,
    scratch: Option<&Path>,
    store: &FactStore,
    backends: &[LoadedBackend],
    subject: RuleSubject<'_>,
    env: &TypeEnv,
    params: &BTreeMap<String, serde_json::Value>,
) -> Vec<(BackendVerdict, Duration)> {
    let mut out = Vec::new();
    for lb in backends {
        if matches!(lb.manifest.execution, BackendExecution::Declarative) {
            continue;
        }
        let start = Instant::now();
        let execution = scratch.map(|scratch| FormalEnvironment {
            verification_root: &opts.verification_root,
            system_root: &opts.system_root,
            scratch,
            path: opts.path.as_deref(),
        });
        let resolution = resolve_backend_tier_in(
            &opts.verification_root,
            &lb.dir,
            &lb.manifest,
            subject,
            env,
            execution.as_ref(),
        );
        if let Some(warning) = &resolution.warning {
            eprintln!("warning: {warning}");
        }
        let tier = resolution.tier;
        let input =
            match build_least_privilege_input(store.connection(), subject, env, params.clone()) {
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
                        },
                        start.elapsed(),
                    ));
                    continue;
                }
            };
        let verdict = match &lb.manifest.execution {
            BackendExecution::Programmatic { .. } => match scratch {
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
                run_formal_backend_in(&lb.dir, &lb.manifest, &input, tier, execution)
            }
            BackendExecution::Declarative => continue,
        };
        out.push((verdict, start.elapsed()));
    }
    out
}

fn format_extractor_store_error(
    phase: &'static str,
    ext_name: &str,
    package_name: &str,
    err: siv_store::StoreError,
) -> RunProjectError {
    let message = match err {
        siv_store::StoreError::TargetEscapesProject { .. }
        | siv_store::StoreError::TargetInaccessible { .. }
        | siv_store::StoreError::EmptyTarget { .. }
        | siv_store::StoreError::OverlappingTargets { .. }
        | siv_store::StoreError::ReservedExtractorVersion { .. }
        | siv_store::StoreError::ManualScopeCollision { .. }
            if ext_name != package_name =>
        {
            format!("[extractors.{ext_name}]: {err}")
        }
        other => other.to_string(),
    };
    RunProjectError {
        extractor: Some(ext_name.to_owned()),
        ..RunProjectError::at(phase, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siv_ir::manifest::BackendManifest;
    use siv_ir::verdict::{L2Tier, Regime};
    use std::fs;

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
                id: "b".into(),
                rule: "p.opaque".into(),
                execution: BackendExecution::Formal {
                    command: vec!["true".into()],
                },
                regime: Regime::ExactStatic,
                blind_spots: Vec::new(),
                error_direction: None,
                timeout_ms: 1000,
                memory_limit_mb: None,
            },
        };
        let mms = vec!["M".to_string()];
        let verdicts = run_custom_backends(
            &EvaluationOptions::new(&tmp, &tmp),
            None,
            &store,
            &[lb],
            RuleSubject::Opaque {
                name: "p.opaque",
                metamodels: &mms,
            },
            &TypeEnv::default(),
            &BTreeMap::new(),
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
