//! Verifier evaluation has no provider or authorization credentials.
mod impact;
mod replay;
mod snapshot;
use anyhow::{Context, Result};
use impact::{catalog, graph, hash, structural};
use serde_json::{Value, json};
use siv_governance::{
    policy::{Decision, Policy, PolicyCatalog, Protection, RequestPolicy},
    report::{EvaluationReport, RevisionContext, ValidationOptions},
    requests::{Request, Scope},
};
use siv_ir::verdict::GuaranteeReport;
use siv_pkg::LoadedProject;
use siv_runner::{
    EvaluationOptions, EvidenceState, RunComparison, compare_evaluations, evaluate_project,
};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Default)]
pub struct Options {
    pub project: PathBuf,
    pub against: Option<String>,
    pub pull_request: Option<PullRequest>,
    pub reference_path: Option<OsString>,
    pub proposed_path: Option<OsString>,
    pub validation_options: ValidationOptions,
    /// Render candidate witnesses without changing comparison or approval inputs.
    pub explain: bool,
}
#[derive(Debug)]
pub struct PullRequest {
    pub repository: String,
    pub number: u64,
    pub base: String,
    pub head: String,
    pub merge: String,
}
pub struct Evaluation {
    pub report: EvaluationReport,
    /// None when the candidate never ran. Preserve a failed execution separately
    /// from an unavailable comparison so the CLI can report its phase and alias.
    pub validation: Option<Result<GuaranteeReport, siv_runner::RunProjectError>>,
}
fn incomplete(report: &mut EvaluationReport, message: impl ToString) {
    report.complete = false;
    report.diagnostics.push(message.to_string());
}
fn request(
    report: &mut EvaluationReport,
    rule: Option<&str>,
    backend: Option<&str>,
    operation: &str,
    policy: RequestPolicy,
    change: Value,
    evidence: Value,
) {
    let scope = Scope {
        rule: rule.map(Into::into),
        backend: backend.map(Into::into),
        operation: operation.into(),
    };
    report.requests.push(Request::new(
        &report.context,
        scope,
        policy,
        change,
        evidence,
    ));
}
fn empty_project(root: &Path) -> Result<()> {
    fs::create_dir_all(root.join("siv"))?;
    fs::write(root.join("siv/deps.toml"), "")?;
    fs::write(root.join("siv/binder.siv"), "binder empty {}")?;
    fs::write(root.join("siv/ruleset.siv"), "ruleset empty {}")?;
    Ok(())
}

/// Evaluation produces an explicit incomplete report for unavailable evidence. Invalid
/// declarations or policies are errors and must never result in a default authorization.
pub fn evaluate(opts: &Options) -> Result<Evaluation> {
    let scratch = snapshot::Scratch::new()?;
    let temp = &scratch.0;
    let mut output = Evaluation {
        report: EvaluationReport::new(RevisionContext::default()),
        validation: None,
    };
    let report = &mut output.report;
    // Candidate validation is the same policy as siv run, including
    // library callers whose options predate mandatory consistency.
    report.validation_options = ValidationOptions {
        l1: true,
        allow_stale: opts.validation_options.allow_stale,
    };
    macro_rules! evidence {
        ($expr:expr) => {
            match $expr {
                Ok(x) => x,
                Err(e) => {
                    incomplete(report, format!("{e:#}"));
                    return Ok(output);
                }
            }
        };
    }
    let roots = evidence!(snapshot::resolve(opts, temp, &mut report.context));
    let bootstrap = !roots.reference.join("siv").try_exists()?;
    if bootstrap {
        empty_project(&roots.reference)?;
    }
    let system = &roots.proposed;
    let proposed = if !system.join("siv").try_exists()? {
        anyhow::ensure!(!bootstrap, "neither revision contains a SIV project");
        let empty = temp.join("removed");
        empty_project(&empty)?;
        empty
    } else {
        system.clone()
    };
    let mut projects = Vec::new();
    for (label, root, repo) in [
        ("base", &roots.reference, &roots.base_repo),
        (
            "candidate",
            &proposed,
            if &proposed == system {
                &roots.repository
            } else {
                &proposed
            },
        ),
    ] {
        let cache = temp.join(format!("{label}-deps"));
        // Validate syntax before attempting network access or running any verifier code.
        siv_pkg::loader::load_project_governance(&root.join("siv/governance.siv"))?;
        let project = match siv_pkg::loader::load_project_with_cache(root, &cache, Some(repo)) {
            Ok(p) => p,
            Err(e @ siv_pkg::PkgError::SnapshotDependency(_)) => {
                incomplete(report, format!("{label} snapshot dependencies: {e}"));
                return Ok(output);
            }
            Err(
                e @ (siv_pkg::PkgError::ProducerBinding(_) | siv_pkg::PkgError::FactSchema { .. }),
            ) if label == "base" => {
                incomplete(report, format!("base producer contract unavailable: {e}"));
                return Ok(output);
            }
            Err(
                e @ (siv_pkg::PkgError::GitFetchFailed { .. }
                | siv_pkg::PkgError::ImportOutsideSnapshot(_)
                | siv_pkg::PkgError::AbsoluteImport { .. }),
            ) => {
                incomplete(report, e);
                return Ok(output);
            }
            Err(e) => return Err(e).with_context(|| format!("loading {label} project")),
        };
        evidence!(project.check_extractor_trust());
        evidence!(project.check_backend_trust());
        let cat = catalog(&project);
        let policy = Policy::resolve(project.governance.as_ref(), &cat)?;
        projects.push((project, cat, policy, cache));
    }
    let [
        (base, old_catalog, policy, base_cache),
        (candidate, new_catalog, _, candidate_cache),
    ] = projects.as_slice()
    else {
        unreachable!()
    };
    let old = structural(&base.governance);
    let new = structural(&candidate.governance);
    if old != new {
        request(
            report,
            None,
            None,
            "governance_changes",
            policy.governance_changes(),
            json!({"file":"siv/governance.siv","before":hash(&old),"after":hash(&new)}),
            Value::Null,
        );
    }
    let gates = evidence!(impact::gate_changes(base, candidate));
    if gates.as_object().is_some_and(|m| !m.is_empty()) {
        request(
            report,
            None,
            None,
            "project_settings",
            policy.default_policy().request(Decision::RequireApproval),
            gates,
            Value::Null,
        );
    }
    let original = evidence!(graph(
        base,
        old_catalog,
        &roots.base_repo,
        base_cache,
        opts.reference_path.as_deref()
    ));
    let proposed_graph = evidence!(graph(
        candidate,
        new_catalog,
        &roots.repository,
        candidate_cache,
        opts.proposed_path.as_deref()
    ));
    let mut comparison = RunComparison::default();
    let mut run_a = EvaluationOptions::new(&base.root, system);
    run_a.governance_reference = true;
    run_a.path = opts.reference_path.clone();
    run_a.temp_dir = Some(temp.clone());
    let mut run_b = EvaluationOptions::new(&candidate.root, system);
    run_b.path = opts.proposed_path.clone();
    run_b.temp_dir = Some(temp.clone());
    run_b.allow_stale = report.validation_options.allow_stale;
    run_b.explain = opts.explain;
    run_b.l1 = report.validation_options.l1;
    let reference = evaluate_project(base, &run_a);
    if let Ok(run) = &reference {
        // Retain the protected side’s baseline decisions even on a repair
        // with no approval request. These warnings do not invalidate evidence.
        report.diagnostics.extend(
            run.report
                .baseline_warnings
                .iter()
                .map(|w| format!("reference: {w}")),
        );
    }
    let proposed_run = evaluate_project(candidate, &run_b);
    match (&reference, &proposed_run) {
        (Ok(a), Ok(b)) => match compare_evaluations(a, b) {
            Ok(diff) => comparison = diff,
            Err(e) => incomplete(report, e),
        },
        (a, b) => {
            if let Err(e) = a {
                incomplete(report, format!("reference execution: {e}"));
            }
            if let Err(e) = b {
                incomplete(report, format!("candidate execution: {e}"));
            }
        }
    }
    if let Ok(run) = &proposed_run
        && !run.report.stale_exceptions.is_empty()
    {
        let mut stale = run
            .report
            .stale_exceptions
            .iter()
            .map(|e| (&e.rule, &e.name))
            .collect::<Vec<_>>();
        stale.sort();
        request(
            report,
            None,
            None,
            "stale_exceptions",
            policy.default_policy().request(Decision::Deny),
            json!({"exceptions": stale}),
            Value::Null,
        );
    }
    // Authorization consumes the saved verdict. Only a completed candidate
    // produces one. The live CLI also needs the underlying execution error.
    report.validation_exit_code = proposed_run.as_ref().ok().map(|run| run.report.exit_code);
    output.validation = Some(proposed_run.map(|run| run.report));
    for reason in &comparison.diagnostics {
        incomplete(report, reason);
    }
    for delta in &comparison.backends {
        if delta.state == EvidenceState::Inconclusive {
            incomplete(
                report,
                format!(
                    "{} / {}: {}",
                    delta.rule,
                    delta.backend,
                    delta.diagnostics.join(", ")
                ),
            );
        }
    }
    let sides = Sides {
        reference: reference.as_ref().ok().map(|r| &r.report),
        base,
        candidate,
        old_catalog,
        new_catalog,
        policy,
    };
    compare(
        &sides,
        &original,
        &proposed_graph,
        &comparison,
        opts,
        report,
    )?;
    report.validate().map_err(anyhow::Error::msg)?;
    Ok(output)
}
struct Sides<'a> {
    reference: Option<&'a GuaranteeReport>,
    base: &'a LoadedProject,
    candidate: &'a LoadedProject,
    old_catalog: &'a PolicyCatalog,
    new_catalog: &'a PolicyCatalog,
    policy: &'a Policy,
}
impl Sides<'_> {
    // Report-only hints. Keep approval identity independent of paths and lines.
    fn lost_examples(&self, rule: &str, backend: &str, sample: &[String]) -> Vec<Value> {
        if sample.is_empty() {
            return vec![];
        }
        let Some(reference) = self.reference else {
            return vec![];
        };
        // Rule-level rows merge duplicate fingerprints across backends. Only
        // use their locations when provenance is unambiguous. Exempted rows
        // retain the producer ID even for hybrid rules.
        let matches = |id: &str| {
            if backend == "declarative" {
                id.strip_prefix("declarative:") == Some(rule)
            } else {
                id == backend
            }
        };
        let findings = reference
            .verdicts
            .iter()
            .filter(|v| {
                v.rule == rule && matches!(v.backends.as_slice(), [b] if matches(&b.backend_id))
            })
            .flat_map(|v| v.findings.iter().chain(&v.baselined_findings))
            .chain(
                reference
                    .exempted_findings
                    .iter()
                    .filter(|row| matches(&row.backend_id))
                    .map(|row| &row.finding)
                    .filter(|f| f.rule == rule),
            );
        let mut selected = std::collections::BTreeMap::new();
        for f in findings {
            if sample.contains(&f.fingerprint) {
                selected.entry(&f.fingerprint).or_insert_with(|| {
                    json!({
                        "fingerprint": f.fingerprint, "entity_id": f.entity_id, "tuple": f.tuple,
                        "source_file": f.source_file, "line": f.line
                    })
                });
            }
        }
        selected.into_values().collect()
    }
    fn alias(&self, rule: &str) -> Option<&str> {
        self.old_catalog
            .rules
            .get(rule)
            .or_else(|| self.new_catalog.rules.get(rule))
            .and_then(|r| r.ruleset.as_deref())
    }
    fn strict(&self, rule: &str) -> bool {
        [self.old_catalog, self.new_catalog].iter().any(|c| {
            c.rules
                .get(rule)
                .is_some_and(|e| !e.strict_backends.is_empty())
        })
    }
}
fn compare(
    s: &Sides<'_>,
    old: &impact::Graph,
    new: &impact::Graph,
    comparison: &RunComparison,
    opts: &Options,
    report: &mut EvaluationReport,
) -> Result<()> {
    let exceptions = impact::exception_changes(s.base, s.candidate);
    let rules: BTreeSet<_> = old
        .keys()
        .chain(new.keys())
        .chain(exceptions.keys())
        .chain(comparison.baselines.keys())
        .chain(comparison.backends.iter().map(|d| &d.rule))
        .collect();
    let mut replay = replay::Replay::default();
    for rule in rules {
        let alias = s.alias(rule);
        let changes = impact::diff(old.get(rule), new.get(rule));
        let removed = old.contains_key(rule) && !new.contains_key(rule);
        let changed = old.contains_key(rule) && !changes.is_empty();
        let mut backends: BTreeSet<&str> = comparison
            .backends
            .iter()
            .filter(|d| d.rule == *rule)
            .map(|d| d.backend.as_str())
            .collect();
        if backends.is_empty() {
            backends.insert("declarative");
        }
        let exception_edits = exceptions.get(rule);
        // An edit is one rule-level decision unless it creates backend-specific debt.
        let new_exemptions = comparison
            .backends
            .iter()
            .any(|d| d.rule == *rule && d.exemptions.gained.count > 0);
        if let Some(edits) = exception_edits
            && !new_exemptions
        {
            request(
                report,
                Some(rule),
                None,
                "exceptions",
                s.policy
                    .rule_in_ruleset(rule, alias, "declarative", s.strict(rule))
                    .exception_request(),
                json!({"edits": edits}),
                Value::Null,
            );
        }
        // Baseline files admit debt per rule, independently of the backend.
        if let Some(debt) = comparison
            .baselines
            .get(rule)
            .filter(|b| b.gained.count > 0)
        {
            request(
                report,
                Some(rule),
                None,
                "baselines",
                s.policy
                    .rule_in_ruleset(rule, alias, "declarative", s.strict(rule))
                    .baseline_request(),
                json!({"rule":rule}),
                json!({"accepted":debt.gained}),
            );
        }
        for backend in backends {
            let delta = comparison
                .backends
                .iter()
                .find(|d| d.rule == *rule && d.backend == backend);
            let policy = s.policy.rule_in_ruleset(
                rule,
                alias,
                backend,
                s.strict(rule) || delta.is_some_and(|d| d.state == EvidenceState::Opaque),
            );
            let growth = delta
                .filter(|d| d.exemptions.gained.count > 0)
                .map(|d| &d.exemptions.gained);
            if growth.is_some() {
                request(
                    report,
                    Some(rule),
                    Some(backend),
                    "exceptions",
                    policy.exception_request(),
                    json!({"edits":exception_edits,"inputs":&changes}),
                    json!({"new_exemptions":growth}),
                );
            }
            let mut reasons = BTreeSet::new();
            let mut evidence = json!({});
            if removed {
                reasons.insert("rule_removed");
            }
            if let Some(d) = delta {
                if let Some(c) = &d.coverage
                    && c.lost.count > 0
                {
                    reasons.insert("coverage_loss");
                    evidence["coverage_lost"] = json!(c.lost);
                }
                if d.violations.lost.count > 0 {
                    reasons.insert("violation_loss");
                    evidence["violations_lost"] = json!(d.violations.lost);
                }
            }
            let has = |prefix: &str| changes.keys().any(|key| key.starts_with(prefix));
            let edited = |prefix: &str| {
                changes
                    .iter()
                    .any(|(k, v)| k.starts_with(prefix) && !v["before"].is_null())
            };
            let executable = changes
                .keys()
                .any(|k| !k.starts_with("scenario:") && !k.starts_with("fixture:"));
            if changed && policy.protection == Protection::Strict && executable {
                reasons.insert("strict");
            }
            if changed && policy.protection >= Protection::Behavioral {
                if edited("fixture:")
                    || (edited("scenario:")
                        && !removed
                        && replay
                            .protected_scenario(s, rule, backend, &changes, opts)
                            .unwrap_or_else(|err| {
                                incomplete(
                                    report,
                                    format!("protected scenarios {rule}/{backend}: {err:#}"),
                                );
                                true
                            }))
                {
                    reasons.insert("protected_test_changed");
                }
                if has("binding:") || has("runtime:") || has("parameters") {
                    reasons.insert("binding_or_configuration");
                }
                if !removed && executable {
                    match replay.inspect(s, rule, backend, &changes, opts) {
                        Ok(l2) => {
                            if l2.needs_review {
                                reasons.insert("l2");
                            }
                            evidence["l2"] = l2.detail;
                        }
                        Err(e) => incomplete(report, format!("L2 {rule}/{backend}: {e:#}")),
                    }
                }
            }
            if !changes.is_empty()
                || !reasons.is_empty()
                || growth.is_some()
                || exception_edits.is_some()
                || comparison.baselines.contains_key(rule)
            {
                let widened = old
                    .get(rule)
                    .into_iter()
                    .chain(new.get(rule))
                    .flat_map(|e| e.keys())
                    .filter(|k| k.starts_with("unknown-schema:"))
                    .collect::<BTreeSet<_>>();
                let mut affected = json!({"rule":rule,"backend":backend,"inputs":changes,"conservative":widened,"delta":delta,"reasons":reasons,
                    "protection": policy.protection});
                if let Some(d) = delta {
                    if d.violations.lost.count > 0 {
                        affected["lost_examples"] =
                            json!(s.lost_examples(rule, backend, &d.violations.lost.sample));
                    }
                    if changed
                        && (changes.contains_key("rule") || changes.contains_key("parameters"))
                        && !removed
                        && d.state == EvidenceState::Known
                        && d.violations.lost.count == 0
                        && d.coverage.as_ref().is_some_and(|c| c.lost.count == 0)
                    {
                        affected["rule_edit_without_observed_loss"] = json!(true);
                    }
                }
                report.affected.push(affected);
            }
            if !reasons.is_empty() {
                evidence["reasons"] = json!(reasons);
                request(
                    report,
                    Some(rule),
                    Some(backend),
                    "verifier_weakening",
                    policy.request(Decision::RequireApproval),
                    json!(changes),
                    evidence,
                );
            }
        }
    }
    Ok(())
}
