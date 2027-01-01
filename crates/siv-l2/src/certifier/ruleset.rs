//! Ruleset-package certification: L0 check, Tier 1 author scenarios, then the per-Back-end
//! differential certification (Tier 2) driven by the Z3 worlds of [`super::worlds`].

use super::oracle::{
    empty_binder, eval_all_declarative_on_facts, eval_single_rule_on_facts,
    reject_undecided_oracle, run_custom_backend_on_facts, run_custom_backend_on_facts_in,
};
use super::report::{
    BackendL2Summary, DiscrepancyKind, DiscrepancySample, L2Report, RuleTestReport, ScenarioOutcome,
};
use super::tally::Tally;
use super::worlds::{
    World, cross_check_declarative_rule, oracle_checked_world, single_rule_model,
    synthesize_worlds, world_key,
};
use crate::error::Result;
use crate::scenario::{
    expectations, matches_rules, mutate_scenario_facts, scenario_files, scenario_to_facts,
};
use siv_ir::ast::{Declaration, ScenarioExpect};
use siv_ir::fact::FactRecord;
use siv_ir::manifest::BackendExecution;
use siv_ir::verdict::{BackendVerdict, L2Tier, Regime, VerdictStatus};
use siv_lang::{TypeEnv, typecheck_files};
use siv_pkg::{LoadedBackend, load_ruleset_package};
use siv_runner::{CertificationEvidence, CertificationInputs, RuleSubject};
use siv_solver::merger::{MergedModel, MergedRule};
use siv_solver::{SolverConfig, VerificationLevel, analyze_model, merge_l0_package_with_params};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Hook that may rewrite the declarative SQL oracle's verdict on a named world before the
/// SMT/SQL cross-check. Exists so tests can force a disagreement between the two oracles.
pub(super) type OracleTamper<'a> = &'a dyn Fn(&str, BackendVerdict) -> BackendVerdict;

#[derive(Clone, Copy)]
enum Purpose<'a> {
    Test { rule: Option<&'a str> },
    Certify,
}

/// Run author examples without certification, synthesis or artifact access.
/// Selection applies to execution only. Parse and typecheck the complete package.
pub fn test_ruleset_package(pkg_dir: &Path, rule: Option<&str>) -> Result<RuleTestReport> {
    let report = run_suite(
        pkg_dir,
        Purpose::Test { rule },
        &SolverConfig::default(),
        0,
        None,
    )?;
    let mut failures = report.missing_expectations;
    for name in report.opaque_without_backend {
        failures.push(format!("opaque rule '{name}' has no executable backend"));
    }
    for backend in report.backends.iter().filter(|b| !b.certified) {
        failures.push(format!(
            "{}: {} failed comparisons, {} technical errors, {} tests",
            backend.backend_id,
            backend.scenarios_failed,
            backend.technical_errors,
            backend.scenarios_run
        ));
        failures.extend(
            backend
                .discrepancies
                .iter()
                .map(|d| format!("{}: {}", d.source, d.detail)),
        );
    }
    Ok(RuleTestReport {
        package: report.package,
        rule: rule.map(str::to_owned),
        passed: failures.is_empty() && report.scenarios.iter().all(|s| s.passed),
        scenarios: report.scenarios,
        warnings: report.warnings,
        failures,
    })
}

/// Runs L2 certification on a Ruleset package (`siv.ruleset.toml`, ADR-007):
/// 1. L0 intrinsic consistency check via Z3.
/// 2. Tier 1: human-auditable `.siv` `scenario` blocks in `l2/{scenarios,positive,negative,mutants}/`;
///    every Back-end is compared against *its own rule's* verdict on the scenario.
/// 3. Tier 2: oracle-guided Z3 differential synthesis (non-vacuous positive worlds, observable
///    blocking clauses, scopes 2..=5) + mutations, classifying exact FP vs FN discrepancies for
///    every programmatic WASM / formal Back-end. Every synthesized world is first cross-checked
///    against the SQL oracle (`SEMANTICS_MISMATCH` on disagreement).
pub fn certify_ruleset_package(
    pkg_dir: &Path,
    solver_cfg: &SolverConfig,
    synth_models_per_polarity: usize,
) -> Result<L2Report> {
    run_suite(
        pkg_dir,
        Purpose::Certify,
        solver_cfg,
        synth_models_per_polarity,
        None,
    )
}

/// Test hook: like [`certify_ruleset_package`], but `oracle_tamper` may rewrite the SQL oracle's
/// verdict on a Z3 world (identified by its source label, e.g. `z3:positive@3#0`) so that the
/// SMT/SQL cross-check can be exercised end to end.
#[doc(hidden)]
pub fn certify_ruleset_package_with_oracle_tamper(
    pkg_dir: &Path,
    solver_cfg: &SolverConfig,
    synth_models_per_polarity: usize,
    oracle_tamper: &dyn Fn(&str, BackendVerdict) -> BackendVerdict,
) -> Result<L2Report> {
    run_suite(
        pkg_dir,
        Purpose::Certify,
        solver_cfg,
        synth_models_per_polarity,
        Some(oracle_tamper),
    )
}

fn run_suite(
    pkg_dir: &Path,
    purpose: Purpose<'_>,
    solver_cfg: &SolverConfig,
    synth_models_per_polarity: usize,
    oracle_tamper: Option<OracleTamper<'_>>,
) -> Result<L2Report> {
    let pkg = load_ruleset_package(pkg_dir)?;
    let mut all_files = pkg.files.clone();

    let mut scenario_entries = Vec::new();
    let suite = siv_pkg::loader::ScenarioSuite::load(pkg_dir)?;
    let per_rule = suite.per_rule;
    let certifying = matches!(purpose, Purpose::Certify);
    let selected = match purpose {
        Purpose::Test { rule } => rule,
        Purpose::Certify => None,
    };
    let evidence = certifying
        .then(|| CertificationEvidence::new(&suite, solver_cfg.scope, synth_models_per_polarity));
    for (bucket, file) in scenario_files(suite)? {
        for d in &file.declarations {
            if let Declaration::Scenario(sc) = d {
                scenario_entries.push((bucket.to_string(), sc.clone()));
            }
        }
        all_files.push(file);
    }

    let env = typecheck_files(&all_files)?;
    let mut merged = merge_l0_package_with_params(&env, &pkg.files, &pkg.manifest.l2.params)?;
    let rule_count = merged.rules.len() + merged.opaque_rules.len();
    let include = |name: &str| selected.is_none_or(|rule| rule == name);
    let selection = selected.map(|name| BTreeSet::from([name.to_owned()]));
    if let Some(name) = selected {
        merged.rules.retain(|rule| include(&rule.name));
        merged.opaque_rules.retain(|rule| include(rule));
        if merged.rules.is_empty() && merged.opaque_rules.is_empty() {
            return Err(crate::L2Error::UnknownRule(name.to_owned()));
        }
    }

    let mut summaries = BTreeMap::new();
    let mut opaque_metamodels: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut warnings = Vec::new();
    for d in pkg.files.iter().flat_map(|f| &f.declarations) {
        let (name, docs) = match d {
            Declaration::Rule(r) if include(&r.name.as_dotted()) => {
                let name = r.name.as_dotted();
                summaries.insert(name.clone(), r.summary.clone());
                (name, &r.docs)
            }
            Declaration::OpaqueRule(o) if include(&o.name.as_dotted()) => {
                let name = o.name.as_dotted();
                opaque_metamodels.insert(
                    name.clone(),
                    o.metamodels.iter().map(|m| m.as_dotted()).collect(),
                );
                (name, &o.docs)
            }
            _ => continue,
        };
        if missing_local_docs(&pkg.root, docs) {
            warnings.push(format!(
                "rule '{name}': local documentation '{docs}' not found relative to package root"
            ));
        }
    }
    warnings.sort();

    // Capture the exact keys before L0. Solver failures can abort before a report
    // exists, and looking up inputs again after the failure could target another key.
    let mut backends = Vec::new();
    let mut artifact_keys = Vec::new();
    for lb in &pkg.backends {
        if !include(&lb.manifest.rule)
            || matches!(lb.manifest.execution, BackendExecution::Declarative)
        {
            continue;
        }
        let subject = merged
            .rules
            .iter()
            .find(|rule| rule.name == lb.manifest.rule)
            .map(RuleSubject::Formal)
            .or_else(|| {
                opaque_metamodels
                    .get(&lb.manifest.rule)
                    .map(|metamodels| RuleSubject::Opaque {
                        name: &lb.manifest.rule,
                        metamodels,
                    })
            });
        let certification = evidence
            .as_ref()
            .zip(subject)
            .map(|(evidence, subject)| {
                CertificationInputs::compute(evidence, &lb.dir, &lb.manifest, subject, &env)
            })
            .transpose()?;
        if let Some(inputs) = &certification {
            artifact_keys.push(inputs.key());
        }
        backends.push((lb, subject, certification));
    }
    let abort = |source| {
        if artifact_keys.is_empty() {
            source
        } else {
            crate::L2Error::CertificationAborted {
                source: Box::new(source),
                artifact_keys: artifact_keys.clone(),
            }
        }
    };

    // Only declarative certificates need the full package L0 analysis, including redundancy.
    let l0 = if certifying && !merged.rules.is_empty() {
        let report = analyze_model(&merged, VerificationLevel::L0, solver_cfg)
            .map_err(|e| abort(e.into()))?;
        if report.has_errors() {
            return Err(abort(crate::L2Error::Consistency(
                report
                    .findings
                    .iter()
                    .filter(|f| f.severity == siv_solver::FindingSeverity::Error)
                    .map(|f| f.message.as_str())
                    .collect::<Vec<_>>()
                    .join("; "),
            )));
        }
        Some(report)
    } else {
        None
    };
    let l0_passed = l0.as_ref().is_none_or(|l| !l.has_failures(false));
    let l0_scope = l0.as_ref().map(|l| l.scope);
    let l0_messages = l0
        .into_iter()
        .flat_map(|l| l.findings)
        .map(|f| f.message)
        .collect();

    // Keep the declarative oracle separate from the package outcome. Opaque
    // verdicts complete the latter, but must never influence a backend's expectation.
    let mut scenario_outcomes = Vec::new();
    let mut scenario_runs: Vec<ScenarioRun> = Vec::new();

    for (bucket, sc) in &scenario_entries {
        if let Some(name) = selected {
            match &sc.expect {
                ScenarioExpect::Rules(items)
                    if !items.iter().any(|(r, _)| r.as_dotted() == name) =>
                {
                    continue;
                }
                // A legacy negative only tells us that some rule fails.
                ScenarioExpect::Fail if rule_count > 1 => {
                    warnings.push(format!("skipped '{}/{}': name the failing rules in l2/scenarios/ for focused tests", bucket, sc.name));
                    continue;
                }
                _ => (),
            }
        }
        let facts = scenario_to_facts(&env, sc).map_err(abort)?;
        let (expected_status, expected_rules) = expectations(sc, bucket, &env, selection.as_ref());
        let (actual, observations) =
            eval_all_declarative_on_facts(&env, &merged, &summaries, &facts).map_err(abort)?;
        scenario_outcomes.push(ScenarioOutcome {
            name: sc.name.clone(),
            bucket: bucket.clone(),
            expected: expected_status.to_string(),
            expected_rules,
            actual,
            passed: actual == expected_status,
            observations,
        });
        scenario_runs.push(ScenarioRun {
            name: sc.name.clone(),
            package_expected: expected_status,
            package_oracle: actual,
            facts,
        });
    }

    // 3. Certify declarative rules + every attached programmatic/formal Back-end
    let mut backend_summaries = Vec::new();
    let mut rules_with_custom_backends = std::collections::HashSet::new();
    let ctx = CertifyCtx {
        evidence: evidence.as_ref(),
        env: &env,
        merged: &merged,
        summaries: &summaries,
        scenarios: &scenario_runs,
        solver_cfg,
        synth_count: synth_models_per_polarity,
        opaque_rule_count: opaque_metamodels.len(),
        oracle_tamper,
    };

    for (lb, subject, certification) in backends {
        rules_with_custom_backends.insert(lb.manifest.rule.clone());
        let summary =
            certify_single_backend(&ctx, subject, certification, lb, &mut scenario_outcomes)
                .map_err(abort)?;
        backend_summaries.push(summary);
    }

    let opaque_without_backend: Vec<_> = opaque_metamodels
        .keys()
        .filter(|name| !rules_with_custom_backends.contains(*name))
        .cloned()
        .collect();
    let mut comparisons = BTreeMap::<String, (usize, usize)>::new();
    for (scenario, outcome) in scenario_runs.iter().zip(&mut scenario_outcomes) {
        // A passing declarative fragment cannot establish a package PASS/FAIL when an opaque rule
        // has no executable Back-end at all.
        if outcome.actual == VerdictStatus::Pass && !opaque_without_backend.is_empty() {
            outcome.actual = VerdictStatus::NoEvidence;
        }
        outcome.passed = outcome.actual == scenario.package_expected
            && matches_rules(
                &outcome.expected_rules,
                outcome
                    .observations
                    .iter()
                    .map(|o| (o.rule.as_str(), o.status)),
            );
        // The custom backends keep their own tallies. Count only named or
        // failed comparisons for declarative rules in a shared scenario.
        for o in &outcome.observations {
            if rules_with_custom_backends.contains(&o.rule) {
                continue;
            }
            let (run, failed) = comparisons.entry(o.rule.clone()).or_default();
            let passed = if outcome.expected_rules.is_empty() {
                outcome.passed
            } else if let Some(expected) = outcome.expected_rules.get(&o.rule) {
                o.status == *expected
            } else if o.status == VerdictStatus::Pass {
                continue;
            } else {
                false
            };
            *run += 1;
            *failed += usize::from(!passed);
        }
    }

    // Pure declarative rules with no custom Back-ends certify as `declarative_exact`
    for rule in &merged.rules {
        if !rules_with_custom_backends.contains(&rule.name) {
            let (run, failed) = comparisons
                .get(rule.name.as_str())
                .copied()
                .unwrap_or_default();
            let cross = cross_check_declarative_rule(&ctx, rule).map_err(abort)?;
            backend_summaries.push(BackendL2Summary {
                backend_id: format!("declarative:{}", rule.name),
                rule: rule.name.clone(),
                regime: Regime::ExactStatic,
                tier: L2Tier::DeclarativeExact,
                scenarios_run: run,
                scenarios_failed: failed,
                scenarios_skipped: scenario_outcomes.len() - run,
                differential_worlds_tested: 0,
                positive_worlds_tested: cross.positive_tested,
                positive_worlds_exercising_guard: cross.positive_exercising_guard,
                negative_worlds_tested: cross.negative_tested,
                false_positives: 0,
                false_negatives: 0,
                technical_errors: 0,
                semantics_mismatches: cross.mismatches,
                discrepancies: cross.discrepancies,
                certified: l0_passed && failed == 0 && cross.mismatches == 0,
                artifact_key: None,
                certification: None,
            });
        }
    }

    let mut missing_expectations = Vec::new();
    if !certifying && (scenario_outcomes.is_empty() || rule_count == 0) {
        missing_expectations.push("no applicable author scenarios for the requested rules".into());
    }
    if certifying && per_rule {
        let missing = uncovered_rules(&merged, &opaque_metamodels, &scenario_outcomes);
        for backend in &mut backend_summaries {
            if missing.contains_key(&backend.rule) {
                backend.certified = false;
            }
        }
        for (name, gaps) in missing {
            missing_expectations.push(format!("{name} needs {}", gaps.join(" and ")));
        }
    }
    let all_scenarios_ok = scenario_outcomes.iter().all(|s| s.passed);
    let all_backends_ok = backend_summaries.iter().all(|b| b.certified);
    let certified = certifying
        && l0_passed
        && all_scenarios_ok
        && all_backends_ok
        && opaque_without_backend.is_empty()
        && missing_expectations.is_empty();

    // Only a fully certified package entitles its custom Back-ends to artifacts, and never on
    // zero evidence (a Back-end that ran no scenario and no differential world proved nothing).
    if certified {
        for b in &mut backend_summaries {
            if b.certified
                && b.certification.is_some()
                && b.scenarios_run + b.differential_worlds_tested > 0
                && siv_runner::is_certifiable_tier(b.tier)
            {
                b.artifact_key = b.certification.as_ref().map(CertificationInputs::key);
            }
        }
    }

    Ok(L2Report {
        package: pkg.manifest.package.name,
        l0_passed,
        l0_scope,
        l0_messages,
        warnings,
        opaque_without_backend,
        missing_expectations,
        scenarios: scenario_outcomes,
        backends: backend_summaries,
        certified,
    })
}

/// Require both outcomes from the shared suite. Legacy package failures, synthetic
/// worlds and unlisted observations cannot supply an authored witness.
fn uncovered_rules(
    merged: &MergedModel,
    opaque: &BTreeMap<String, Vec<String>>,
    scenarios: &[ScenarioOutcome],
) -> BTreeMap<String, Vec<&'static str>> {
    let mut passing = BTreeSet::new();
    let mut exercised = BTreeSet::new();
    let mut failing = BTreeSet::new();
    for sc in scenarios
        .iter()
        .filter(|s| s.bucket == "scenarios" && s.passed)
    {
        for o in &sc.observations {
            let name = o.rule.as_str();
            match sc.expected_rules.get(name) {
                Some(VerdictStatus::Pass) => {
                    passing.insert(name);
                    if o.backend_id.starts_with("declarative:")
                        && o.entities_evaluated.is_some_and(|count| count > 0)
                    {
                        exercised.insert(name);
                    }
                }
                Some(VerdictStatus::Fail) => {
                    failing.insert(name);
                }
                _ => (),
            }
        }
    }
    let mut missing = BTreeMap::<String, Vec<&'static str>>::new();
    let formal = merged
        .rules
        .iter()
        .map(|r| (&r.name, !r.is_prohibition && !r.for_vars.is_empty()));
    for (name, needs_subject) in formal.chain(opaque.keys().map(|name| (name, false))) {
        if needs_subject && !exercised.contains(name.as_str()) {
            missing
                .entry(name.clone())
                .or_default()
                .push("a PASS with at least one selected subject");
        } else if !passing.contains(name.as_str()) {
            missing.entry(name.clone()).or_default().push("a PASS");
        }
        if !failing.contains(name.as_str()) {
            missing.entry(name.clone()).or_default().push("a FAIL");
        }
    }
    missing
}

/// Check only package paths. Exclude URLs, network paths and link fragments
/// before touching the filesystem. Certification never fetches documentation.
fn missing_local_docs(root: &Path, docs: &str) -> bool {
    let path = docs.split(['#', '?']).next().unwrap_or_default();
    !path.is_empty()
        && !path.starts_with("//")
        && !path.starts_with(r"\")
        && !path.contains("://")
        && !root.join(path).is_file()
}

/// One lowered author scenario, evaluated once against the whole package.
pub(super) struct ScenarioRun {
    pub(super) name: String,
    /// The scenario's own `expect` (package level: every rule together).
    pub(super) package_expected: VerdictStatus,
    /// What the declarative oracle said about the whole package on these facts.
    pub(super) package_oracle: VerdictStatus,
    pub(super) facts: Vec<FactRecord>,
}

/// Everything `certify_single_backend` needs from the package-level run.
pub(super) struct CertifyCtx<'a> {
    pub(super) evidence: Option<&'a CertificationEvidence>,
    pub(super) env: &'a TypeEnv,
    pub(super) merged: &'a MergedModel,
    pub(super) summaries: &'a BTreeMap<String, String>,
    pub(super) scenarios: &'a [ScenarioRun],
    pub(super) solver_cfg: &'a SolverConfig,
    pub(super) synth_count: usize,
    pub(super) opaque_rule_count: usize,
    pub(super) oracle_tamper: Option<OracleTamper<'a>>,
}

/// Per-rule expectation of a scenario for this Back-end (M-L2-1): the verdict of *this rule's*
/// declarative oracle on the scenario facts, never the package-level `expect` (a scenario that
/// only violates another rule says nothing about this one). Opaque rules have no oracle: the
/// package-level `expect` is used only where it determines their verdict unambiguously
/// (`expect pass`: every rule passes; `expect fail` with no formal rule failing and a single
/// opaque rule: that rule is the culprit); otherwise there is no individual expectation.
pub(super) fn tier1_expectation(
    ctx: &CertifyCtx<'_>,
    single_model: &MergedModel,
    target_rule: Option<&MergedRule>,
    opaque: bool,
    sc: &ScenarioRun,
) -> Result<Option<VerdictStatus>> {
    if let Some(rule) = target_rule {
        let summary = ctx
            .summaries
            .get(&rule.name)
            .map(String::as_str)
            .unwrap_or("");
        let verdict = eval_single_rule_on_facts(
            ctx.env,
            single_model,
            rule,
            summary,
            &sc.facts,
            &empty_binder(),
        )?;
        reject_undecided_oracle(&verdict)?;
        return Ok(Some(verdict.status));
    }
    Ok(match sc.package_expected {
        VerdictStatus::Pass => Some(VerdictStatus::Pass),
        _ if opaque && ctx.opaque_rule_count == 1 && sc.package_oracle == VerdictStatus::Pass => {
            Some(VerdictStatus::Fail)
        }
        _ => None,
    })
}

pub(super) fn certify_single_backend(
    ctx: &CertifyCtx<'_>,
    subject: Option<RuleSubject<'_>>,
    certification: Option<CertificationInputs>,
    lb: &LoadedBackend,
    outcomes: &mut [ScenarioOutcome],
) -> Result<BackendL2Summary> {
    let env = ctx.env;
    let mut tally = Tally::default();

    // Reject a Back-end whose `backend.toml` names a rule that does not exist in the package.
    let Some(subject) = subject else {
        return Ok(BackendL2Summary {
            backend_id: lb.manifest.id.clone(),
            rule: lb.manifest.rule.clone(),
            regime: lb.manifest.regime,
            tier: L2Tier::Uncertified,
            scenarios_run: 0,
            scenarios_failed: 0,
            scenarios_skipped: 0,
            differential_worlds_tested: 0,
            positive_worlds_tested: 0,
            positive_worlds_exercising_guard: 0,
            negative_worlds_tested: 0,
            false_positives: 0,
            false_negatives: 0,
            technical_errors: 1,
            semantics_mismatches: 0,
            discrepancies: vec![DiscrepancySample {
                source: format!("backend:{}", lb.manifest.id),
                kind: DiscrepancyKind::Error,
                frontend_status: VerdictStatus::Error,
                backend_status: VerdictStatus::Skipped,
                detail: format!(
                    "Back-end '{}' references rule '{}', which does not exist in this package",
                    lb.manifest.id, lb.manifest.rule
                ),
            }],
            certified: false,
            artifact_key: None,
            certification: None,
        });
    };
    let target_rule = match subject {
        RuleSubject::Formal(rule) => Some(rule),
        RuleSubject::Opaque { .. } => None,
    };
    let rule_params = target_rule.map(|r| r.params.clone()).unwrap_or_default();

    // Single-rule MergedModel for per-rule oracle evaluation and focused Z3 synthesis
    let single_model = target_rule.map(|rule| single_rule_model(ctx.merged, rule));
    let tier1_model = single_model.as_ref().unwrap_or(ctx.merged);

    // Tier 1: Author `.siv` scenarios, compared against this rule's own oracle verdict
    for (sc, outcome) in ctx.scenarios.iter().zip(outcomes.iter_mut()) {
        let explicit = !outcome.expected_rules.is_empty();
        let expected = if explicit {
            outcome.expected_rules.get(&lb.manifest.rule).copied()
        } else {
            tier1_expectation(ctx, tier1_model, target_rule, target_rule.is_none(), sc)?
        };
        // Even an unattributed scenario can expose a technical failure. Run it
        // without granting credit for a failure already explained by the oracle.
        let bv = run_custom_backend_on_facts(env, lb, subject, &rule_params, &sc.facts)?;
        outcome.observations.push((&bv).into());
        // Merge opaque Back-end verdicts into the package scenario outcome (`Error > Fail > Pass`).
        if target_rule.is_none() || (explicit && bv.status == VerdictStatus::Error) {
            outcome.actual = match (outcome.actual, bv.status) {
                (VerdictStatus::Error, _) | (_, VerdictStatus::Error) => VerdictStatus::Error,
                (VerdictStatus::Fail, _) | (_, VerdictStatus::Fail) => VerdictStatus::Fail,
                (previous, VerdictStatus::Pass) => previous,
                _ => VerdictStatus::NoEvidence,
            };
        }
        if let Some(expected) = expected {
            tally.scenarios_run += 1;
            if bv.status != expected {
                tally.scenarios_failed += 1;
                tally.record_backend_discrepancy(format!("scenario:{}", sc.name), expected, &bv);
            }
        } else if explicit {
            if bv.status == VerdictStatus::Pass {
                tally.scenarios_skipped += 1;
            } else {
                // A second failure cannot hide behind a named failing rule.
                tally.scenarios_run += 1;
                tally.scenarios_failed += 1;
                tally.record_backend_discrepancy(
                    format!("scenario:{}", sc.name),
                    VerdictStatus::Pass,
                    &bv,
                );
            }
        } else if bv.status == VerdictStatus::Error {
            tally.scenarios_run += 1;
            tally.scenarios_failed += 1;
            tally.record_backend_discrepancy(
                format!("scenario:{}", sc.name),
                sc.package_expected,
                &bv,
            );
        } else if bv.status == VerdictStatus::Fail && sc.package_oracle == VerdictStatus::Pass {
            // This opaque rule witnessed the package-level `expect fail`.
            tally.scenarios_run += 1;
        } else {
            tally.scenarios_skipped += 1;
        }
    }

    // Tier 2: Oracle-guided differential testing (only when rule has a formal `.siv` Front-end)
    if ctx.evidence.is_some()
        && let (Some(rule), Some(single_model)) = (target_rule, single_model.as_ref())
    {
        let rule_summary = ctx
            .summaries
            .get(&rule.name)
            .map(String::as_str)
            .unwrap_or("");

        // Distinct observable worlds only: a world already present (as a Z3 world, a scenario
        // mutant, ...) is never compared twice nor counted twice.
        let mut seen: BTreeSet<String> = BTreeSet::new();
        // 2a/2b. Z3 positive (`Formula`, guard exercised) and negative (`not Formula`) worlds
        let mut test_worlds =
            synthesize_worlds(single_model, ctx.solver_cfg, ctx.synth_count, &mut seen)?;

        // 2c. Oracle-checked mutants of author positive scenarios
        for (sc, outcome) in ctx.scenarios.iter().zip(outcomes.iter()) {
            let positive = if outcome.expected_rules.is_empty() {
                sc.package_expected == VerdictStatus::Pass
            } else {
                outcome.expected_rules.get(&rule.name) == Some(&VerdictStatus::Pass)
            };
            if !positive {
                continue;
            }
            for (mut_label, mut_facts) in mutate_scenario_facts(env, &sc.facts) {
                if seen.insert(world_key(&mut_facts)) {
                    test_worlds.push(World {
                        source: format!("{}/{mut_label}", sc.name),
                        facts: mut_facts,
                        binder: empty_binder(),
                        polarity: None,
                    });
                }
            }
        }

        for world in test_worlds {
            let Some(oracle) =
                oracle_checked_world(ctx, single_model, rule, rule_summary, &world, &mut tally)?
            else {
                continue;
            };
            let bv = run_custom_backend_on_facts_in(
                env,
                lb,
                subject,
                &rule_params,
                &world.facts,
                &world.binder,
                None,
            )?;
            tally.diff_tested += 1;
            if bv.status != oracle.status {
                tally.record_backend_discrepancy(world.source, oracle.status, &bv);
            }
        }
    }

    // Tier reflects the evidence actually gathered, never an assumption:
    // - `differential`: the rule has a formal `.siv` oracle and at least one world was compared;
    // - `empirical`: author `.siv` scenarios ran against the Back-end;
    // - `uncertified`: no evidence at all.
    let tier = if target_rule.is_some() && tally.diff_tested > 0 {
        L2Tier::Differential
    } else if tally.scenarios_run > 0 {
        L2Tier::Empirical
    } else {
        L2Tier::Uncertified
    };

    let certified = tier != L2Tier::Uncertified
        && tally.certified(lb.manifest.regime, lb.manifest.error_direction);

    Ok(BackendL2Summary {
        backend_id: lb.manifest.id.clone(),
        rule: lb.manifest.rule.clone(),
        regime: lb.manifest.regime,
        tier,
        scenarios_run: tally.scenarios_run,
        scenarios_failed: tally.scenarios_failed,
        scenarios_skipped: tally.scenarios_skipped,
        differential_worlds_tested: tally.diff_tested,
        positive_worlds_tested: tally.positive_tested,
        positive_worlds_exercising_guard: tally.positive_exercising_guard,
        negative_worlds_tested: tally.negative_tested,
        false_positives: tally.fps,
        false_negatives: tally.fns,
        technical_errors: tally.tech_errors,
        semantics_mismatches: tally.mismatches,
        discrepancies: tally.discrepancies,
        certified,
        artifact_key: None,
        certification,
    })
}
