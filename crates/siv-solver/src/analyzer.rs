use crate::error::Result;
use crate::merger::MergedModel;
use crate::smt::{
    SmtEncoder, attr_sym, bc_sym, cartesian_slots, exc_toggle_sym, has_sym, in_sym, rel_sym, smt_or,
};
use crate::z3::{SatStatus, SolverConfig, Z3Session};
use serde::{Deserialize, Serialize};
use siv_ir::ast::{PrimType, ScenarioDecl};
use siv_ir::profile::SolverQueryProfile;
use siv_lang::typecheck::Ty;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum VerificationLevel {
    L0,
    L1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Fail,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    GlobalUnsat,
    DeadBoundClass,
    VacuousType,
    DeadAntecedent,
    RedundantRule,
    DeadException,
    /// An `except` item targets a rule that the project's `ruleset` does not enable.
    InactiveException,
    Inconclusive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisFinding {
    pub kind: FindingKind,
    pub severity: FindingSeverity,
    pub subject: String,
    pub message: String,
    pub unsat_core: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisReport {
    pub level: VerificationLevel,
    pub scope: usize,
    pub rules_checked: usize,
    pub opaque_rules: Vec<String>,
    pub bound_classes_checked: usize,
    pub exceptions_checked: usize,
    pub findings: Vec<AnalysisFinding>,
}

impl AnalysisReport {
    pub fn has_errors(&self) -> bool {
        self.findings
            .iter()
            .any(|f| f.severity == FindingSeverity::Error)
    }

    pub fn has_failures(&self, strict: bool) -> bool {
        self.findings.iter().any(|f| {
            matches!(f.severity, FindingSeverity::Fail | FindingSeverity::Error)
                || (strict && f.severity == FindingSeverity::Warn)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanExistResult {
    pub scenario: String,
    pub can_exist: bool,
    #[serde(default)]
    pub inconclusive: bool,
    pub scope: usize,
    pub blocking_core: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynthesisModel {
    pub assignments: BTreeMap<String, String>,
}

/// Runs ADR-008 Queries 1, 2, and 3 over a single incremental Z3 session:
/// 1. Global satisfiability (`FAIL` on UNSAT + minimal unsat core)
/// 2. Redundancy sweep (`WARN`, `--strict` -> `FAIL`)
/// 3. Dead bound classes & dead rule antecedents (`FAIL` against vacuous truth) + unnecessary exceptions (`WARN`)
pub fn analyze_model(
    model: &MergedModel,
    level: VerificationLevel,
    cfg: &SolverConfig,
) -> Result<AnalysisReport> {
    analyze_model_with_profile(model, level, cfg, None)
}

/// Like [analyze_model], with optional timing from the start of each incremental
/// frame through its satisfiability response. Never replay a query for profiling.
pub fn analyze_model_with_profile(
    model: &MergedModel,
    level: VerificationLevel,
    cfg: &SolverConfig,
    mut queries: Option<&mut Vec<SolverQueryProfile>>,
) -> Result<AnalysisReport> {
    cfg.validate()?;
    let mut enc = SmtEncoder::new(model, cfg.scope);
    let prelude = enc.emit_prelude()?;

    // Encode all rules up front so any lazy reachability definitions are emitted at top level
    let mut encoded_rules = Vec::with_capacity(model.rules.len());
    for (idx, rule) in model.rules.iter().enumerate() {
        let smt_expr = enc.encode_rule(rule)?;
        let smt_name = format!("rule_{idx}");
        enc.named_labels
            .insert(smt_name.clone(), format!("rule:{}", rule.name));
        encoded_rules.push((smt_name, rule.name.clone(), smt_expr));
    }

    // Encode all non-vacuity & dead-antecedent probes up front (in case a guard uses `reaches`):
    // 1. Every distinct quantified entity/subset type appearing in any rule's `for` vars must be
    //    able to have >= 1 instance (catches unconditional contradictions like `s.n > 5` & `s.n < 3` in L0).
    // 2. Every rule's `for` tuple (+ optional `when` guard) must be satisfiable (catches multi-var
    //    unconditional contradictions and dead `when` guards).
    // 3. Every `BoundClass` intersecting a rule's `when` guard must be satisfiable (cross-package L1).
    struct AntecedentProbe {
        subject: String,
        desc: String,
        rule_label: String,
        is_explicit_prohibition: bool,
        probe_smt: String,
    }

    let mut quantified_types: BTreeSet<String> = BTreeSet::new();
    let mut antecedent_probes: Vec<AntecedentProbe> = Vec::new();
    for rule in &model.rules {
        for (_, vty) in &rule.for_vars {
            quantified_types.insert(vty.clone());
        }
        let rule_label = format!("rule:{}", rule.name);
        let explicit_prohibition = is_explicit_prohibition(rule);
        if let Some(ref guard) = rule.when_guard {
            // Standalone rule antecedent check
            let probe = enc.encode_exists_tuple(&rule.for_vars, None, Some(guard))?;
            antecedent_probes.push(AntecedentProbe {
                subject: rule.name.clone(),
                desc: format!("rule '{}' when-guard", rule.name),
                rule_label: rule_label.clone(),
                is_explicit_prohibition: explicit_prohibition,
                probe_smt: probe,
            });

            // Cross-package vacuous-truth check: intersect rule's `when` guard with every BoundClass
            // targeting any `for` variable of this rule (catches `no_physical_delete` vs `purge_expired` on `invoice_pdfs`!)
            for (vname, vty) in &rule.for_vars {
                for bc in &model.bound_classes {
                    if bc
                        .targets
                        .iter()
                        .any(|bt| model.env.is_subtype(bt, vty) || model.env.is_subtype(vty, bt))
                    {
                        let probe = enc.encode_exists_tuple(
                            &rule.for_vars,
                            Some((vname.as_str(), bc.id.as_str())),
                            Some(guard),
                        )?;
                        antecedent_probes.push(AntecedentProbe {
                            subject: format!("{} @ {}", rule.name, bc.id),
                            desc: format!(
                                "bound class '{}' matching '{}' when-guard",
                                bc.id, rule.name
                            ),
                            rule_label: rule_label.clone(),
                            is_explicit_prohibition: explicit_prohibition,
                            probe_smt: probe,
                        });
                    }
                }
            }
        } else if rule.for_vars.len() > 1 {
            // Unconditional multi-variable rule: ensure a non-empty tuple of all `for` vars can coexist
            let probe = enc.encode_exists_tuple(&rule.for_vars, None, None)?;
            antecedent_probes.push(AntecedentProbe {
                subject: rule.name.clone(),
                desc: format!("rule '{}' quantified domain", rule.name),
                rule_label,
                is_explicit_prohibition: explicit_prohibition,
                probe_smt: probe,
            });
        }
    }

    let type_probes: Vec<(String, String)> = quantified_types
        .into_iter()
        .map(|ty| {
            let any_instance: Vec<String> = (0..cfg.scope).map(|i| in_sym(&ty, i)).collect();
            (ty, smt_or(&any_instance))
        })
        .collect();

    let mut exception_probes: Vec<(String, String, String)> = Vec::new();
    for exc in &model.exceptions {
        let probe = enc.encode_exception_probe(exc)?;
        exception_probes.push((exc.id.clone(), exc.rule_name.clone(), probe));
    }

    let extra_decls = enc.take_pending_decls();

    let mut z3 = Z3Session::start(cfg)?;
    z3.send(&prelude)?;
    z3.send(&extra_decls)?;

    let mut findings = Vec::new();

    // An exception on a rule the ruleset leaves out is accepted but has no effect; say so.
    for inactive in &model.inactive_exceptions {
        findings.push(AnalysisFinding {
            kind: FindingKind::InactiveException,
            severity: FindingSeverity::Warn,
            subject: inactive.id.clone(),
            message: format!(
                "Exception '{}' targets rule '{}', which the ruleset does not enable, so it has no effect (because: {})",
                inactive.id, inactive.rule_name, inactive.because
            ),
            unsat_core: Vec::new(),
        });
    }

    let enabled = queries.is_some();
    let mut check = |z3: &mut Z3Session, start: Option<Instant>, kind: &str, subject: &str| {
        let result = z3.check_sat();
        if let (Some(rows), Some(start)) = (queries.as_deref_mut(), start) {
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
            rows.push(SolverQueryProfile {
                kind: kind.to_owned(),
                subject: subject.to_owned(),
                result: match &result {
                    Ok(SatStatus::Sat) => "sat",
                    Ok(SatStatus::Unsat) => "unsat",
                    Ok(SatStatus::Unknown) => "unknown",
                    Err(_) => "error",
                }
                .to_owned(),
                elapsed_ms,
            });
        }
        result
    };

    // Base frame with all rules asserted + all exceptions enabled
    let start = enabled.then(Instant::now);
    z3.push()?;
    for (smt_name, _, smt_expr) in &encoded_rules {
        z3.send(&format!("(assert (! {smt_expr} :named {smt_name}))"))?;
    }
    // Exception toggles are plain (unnamed) assertions: enabling an exception only ever relaxes a
    // rule, so naming the toggle would only add noise to unsat cores.
    for idx in 0..model.exceptions.len() {
        z3.send(&format!("(assert {})", exc_toggle_sym(idx)))?;
    }

    // --- Query 1: Global Satisfiability ---
    match check(&mut z3, start, "global", "global")? {
        SatStatus::Unsat => {
            let core = z3
                .get_unsat_core()?
                .into_iter()
                .map(|s| enc.human_label(&s))
                .collect();
            findings.push(AnalysisFinding {
                kind: FindingKind::GlobalUnsat,
                severity: FindingSeverity::Fail,
                subject: "global".to_string(),
                message: format!(
                    "No valid system exists within scope {} that satisfies all active rules simultaneously",
                    cfg.scope
                ),
                unsat_core: core,
            });
            z3.pop()?;
            return Ok(AnalysisReport {
                level,
                scope: cfg.scope,
                rules_checked: model.rules.len(),
                opaque_rules: model.opaque_rules.clone(),
                bound_classes_checked: model.bound_classes.len(),
                exceptions_checked: model.exceptions.len(),
                findings,
            });
        }
        SatStatus::Unknown => {
            findings.push(inconclusive_finding("global", "global satisfiability", cfg));
            z3.pop()?;
            return Ok(AnalysisReport {
                level,
                scope: cfg.scope,
                rules_checked: model.rules.len(),
                opaque_rules: model.opaque_rules.clone(),
                bound_classes_checked: model.bound_classes.len(),
                exceptions_checked: model.exceptions.len(),
                findings,
            });
        }
        SatStatus::Sat => {}
    }

    // --- Query 3a: Dead Bound Classes (every bound class must be able to have >= 1 instance) ---
    for bc in &model.bound_classes {
        let any_instance: Vec<String> = (0..cfg.scope).map(|i| bc_sym(&bc.id, i)).collect();
        let start = enabled.then(Instant::now);
        z3.push()?;
        z3.send(&format!("(assert {})", smt_or(&any_instance)))?;
        match check(&mut z3, start, "bound_class", &bc.id)? {
            SatStatus::Unsat => {
                let core = z3
                    .get_unsat_core()?
                    .into_iter()
                    .map(|s| enc.human_label(&s))
                    .collect();
                findings.push(AnalysisFinding {
                    kind: FindingKind::DeadBoundClass,
                    severity: FindingSeverity::Fail,
                    subject: bc.id.clone(),
                    message: format!(
                        "Bound class '{}' is impossible within scope {} (vacuous truth): no instance can satisfy all active rules",
                        bc.id, cfg.scope
                    ),
                    unsat_core: core,
                });
            }
            SatStatus::Unknown => {
                findings.push(inconclusive_finding(
                    &bc.id,
                    &format!("bound class '{}' non-vacuity", bc.id),
                    cfg,
                ));
            }
            SatStatus::Sat => {}
        }
        z3.pop()?;
    }

    // --- Query 3a2: Non-Vacuity of Quantified Types (multi-contributor contradictions only) ---
    for (ty, probe_smt) in &type_probes {
        let start = enabled.then(Instant::now);
        z3.push()?;
        z3.send(&format!("(assert {probe_smt})"))?;
        match check(&mut z3, start, "quantified_type", ty)? {
            SatStatus::Unsat => {
                let core: Vec<String> = z3
                    .get_unsat_core()?
                    .into_iter()
                    .map(|s| enc.human_label(&s))
                    .collect();
                // A single rule forbidding a type (e.g. `for c: LegacyCall forbid true`) is a
                // legitimate prohibition, not a contradiction; only flag >= 2 contributors.
                if core_contributor_count(&core) >= 2 {
                    findings.push(AnalysisFinding {
                        kind: FindingKind::VacuousType,
                        severity: FindingSeverity::Fail,
                        subject: ty.clone(),
                        message: format!(
                            "Quantified type '{ty}' is impossible within scope {} (vacuous truth): active rules are only satisfiable when '{ty}' is empty",
                            cfg.scope
                        ),
                        unsat_core: core,
                    });
                }
            }
            SatStatus::Unknown => {
                findings.push(inconclusive_finding(
                    ty,
                    &format!("quantified type '{ty}' non-vacuity"),
                    cfg,
                ));
            }
            SatStatus::Sat => {}
        }
        z3.pop()?;
    }

    // --- Query 3b: Dead Rule Antecedents (and BoundClass x When-Guard intersections) ---
    for probe in &antecedent_probes {
        let start = enabled.then(Instant::now);
        z3.push()?;
        z3.send(&format!("(assert {})", probe.probe_smt))?;
        match check(&mut z3, start, "antecedent", &probe.subject)? {
            SatStatus::Unsat => {
                let core: Vec<String> = z3
                    .get_unsat_core()?
                    .into_iter()
                    .map(|s| enc.human_label(&s))
                    .collect();
                let contributors = core_contributor_count(&core);
                if core.is_empty() {
                    findings.push(AnalysisFinding {
                        kind: FindingKind::DeadAntecedent,
                        severity: FindingSeverity::Fail,
                        subject: probe.subject.clone(),
                        message: format!(
                            "Self-contradictory guard on {}: no instance can ever satisfy this condition (within scope {})",
                            probe.desc, cfg.scope
                        ),
                        unsat_core: core,
                    });
                } else if contributors == 1
                    && probe.is_explicit_prohibition
                    && core[0] == probe.rule_label
                {
                    // Explicit single-rule prohibitions (e.g. `for c: Call when c.raw == true forbid true`)
                    // intentionally forbid matching instances (ADR-008).
                } else {
                    let message = if contributors == 1 && core[0] == probe.rule_label {
                        format!(
                            "Self-contradictory rule on {}: within scope {}, no instance can satisfy both this condition and the rule's own body",
                            probe.desc, cfg.scope
                        )
                    } else {
                        format!(
                            "Conflict on {}: within scope {}, no instance can satisfy both this condition and all active rules",
                            probe.desc, cfg.scope
                        )
                    };
                    findings.push(AnalysisFinding {
                        kind: FindingKind::DeadAntecedent,
                        severity: FindingSeverity::Fail,
                        subject: probe.subject.clone(),
                        message,
                        unsat_core: core,
                    });
                }
            }
            SatStatus::Unknown => {
                findings.push(inconclusive_finding(&probe.subject, &probe.desc, cfg));
            }
            SatStatus::Sat => {}
        }
        z3.pop()?;
    }

    // --- Query 3c: Dead Exceptions (bound class + exception `when` guard must be satisfiable) ---
    for (exc_id, rule_name, probe_smt) in &exception_probes {
        let start = enabled.then(Instant::now);
        z3.push()?;
        z3.send(&format!("(assert {probe_smt})"))?;
        match check(&mut z3, start, "exception", exc_id)? {
            SatStatus::Unsat => {
                let core: Vec<String> = z3
                    .get_unsat_core()?
                    .into_iter()
                    .map(|s| enc.human_label(&s))
                    .collect();
                let message = if core.is_empty() {
                    format!(
                        "Exception '{exc_id}' on rule '{rule_name}' has a self-contradictory `when` guard (within scope {})",
                        cfg.scope
                    )
                } else {
                    format!(
                        "Exception '{exc_id}' on rule '{rule_name}' is dead (impossible within scope {}): no instance can match its bound class and `when` guard under active rules",
                        cfg.scope
                    )
                };
                findings.push(AnalysisFinding {
                    kind: FindingKind::DeadException,
                    severity: FindingSeverity::Fail,
                    subject: exc_id.clone(),
                    message,
                    unsat_core: core,
                });
            }
            SatStatus::Unknown => {
                findings.push(inconclusive_finding(
                    exc_id,
                    &format!("dead-exception check for '{exc_id}'"),
                    cfg,
                ));
            }
            SatStatus::Sat => {}
        }
        z3.pop()?;
    }

    // Pop the base frame (with all rules + exceptions enabled) so we can run Redundancy sweep
    z3.pop()?;

    // --- Query 2: Redundancy Sweep (only if there are >= 2 rules and no FAIL/ERROR findings) ---
    let has_conflicts = findings
        .iter()
        .any(|f| matches!(f.severity, FindingSeverity::Fail | FindingSeverity::Error));
    if !has_conflicts && encoded_rules.len() >= 2 {
        for i in 0..encoded_rules.len() {
            let start = enabled.then(Instant::now);
            z3.push()?;
            // Enable all exceptions
            for idx in 0..model.exceptions.len() {
                z3.send(&format!("(assert {})", exc_toggle_sym(idx)))?;
            }
            // Assert all rules EXCEPT i
            for (j, (_, _, smt_expr)) in encoded_rules.iter().enumerate() {
                if j != i {
                    z3.send(&format!("(assert {smt_expr})"))?;
                }
            }
            // Assert (not rule_i)
            z3.send(&format!("(assert (not {}))", encoded_rules[i].2))?;
            match check(&mut z3, start, "redundancy", &encoded_rules[i].1)? {
                SatStatus::Unsat => {
                    findings.push(AnalysisFinding {
                        kind: FindingKind::RedundantRule,
                        severity: FindingSeverity::Warn,
                        subject: encoded_rules[i].1.clone(),
                        message: format!(
                            "Rule '{}' is already implied by the remaining active rules (within scope {})",
                            encoded_rules[i].1, cfg.scope
                        ),
                        unsat_core: Vec::new(),
                    });
                }
                SatStatus::Unknown => {
                    findings.push(inconclusive_finding(
                        &encoded_rules[i].1,
                        &format!("redundancy check for rule '{}'", encoded_rules[i].1),
                        cfg,
                    ));
                }
                SatStatus::Sat => {}
            }
            z3.pop()?;
        }
    }

    Ok(AnalysisReport {
        level,
        scope: cfg.scope,
        rules_checked: model.rules.len(),
        opaque_rules: model.opaque_rules.clone(),
        bound_classes_checked: model.bound_classes.len(),
        exceptions_checked: model.exceptions.len(),
        findings,
    })
}

/// Query 5 (ADR-008): Derived Obligations — checks whether a concrete `.siv` `scenario`
/// can exist under all active rules + Binder + Exceptions (`siv verify --can-exist`).
pub fn check_can_exist(
    model: &MergedModel,
    scenario: &ScenarioDecl,
    cfg: &SolverConfig,
) -> Result<CanExistResult> {
    cfg.validate()?;
    siv_lang::typecheck_scenario(&model.env, scenario)?;
    let mut enc = SmtEncoder::new(model, cfg.scope);
    enc.add_scenario_strings(scenario);
    let prelude = enc.emit_prelude()?;

    let mut encoded_rules = Vec::with_capacity(model.rules.len());
    for (idx, rule) in model.rules.iter().enumerate() {
        let smt_expr = enc.encode_rule(rule)?;
        let smt_name = format!("rule_{idx}");
        enc.named_labels
            .insert(smt_name.clone(), format!("rule:{}", rule.name));
        encoded_rules.push((smt_name, smt_expr));
    }
    let scenario_smt = enc.encode_scenario(scenario)?;
    let extra_decls = enc.take_pending_decls();

    let mut z3 = Z3Session::start(cfg)?;
    z3.send(&prelude)?;
    z3.send(&extra_decls)?;
    for (smt_name, smt_expr) in &encoded_rules {
        z3.send(&format!("(assert (! {smt_expr} :named {smt_name}))"))?;
    }
    for idx in 0..model.exceptions.len() {
        z3.send(&format!("(assert {})", exc_toggle_sym(idx)))?;
    }
    z3.send(&format!(
        "(assert (! {scenario_smt} :named target_scenario))"
    ))?;
    enc.named_labels.insert(
        "target_scenario".to_string(),
        format!("scenario:{}", scenario.name),
    );

    match z3.check_sat()? {
        SatStatus::Sat => Ok(CanExistResult {
            scenario: scenario.name.clone(),
            can_exist: true,
            inconclusive: false,
            scope: cfg.scope,
            blocking_core: Vec::new(),
        }),
        SatStatus::Unsat => {
            let core = z3
                .get_unsat_core()?
                .into_iter()
                .map(|s| enc.human_label(&s))
                .collect();
            Ok(CanExistResult {
                scenario: scenario.name.clone(),
                can_exist: false,
                inconclusive: false,
                scope: cfg.scope,
                blocking_core: core,
            })
        }
        SatStatus::Unknown => Ok(CanExistResult {
            scenario: scenario.name.clone(),
            can_exist: false,
            inconclusive: true,
            scope: cfg.scope,
            blocking_core: vec!["solver:unknown".to_string()],
        }),
    }
}

/// Returns `true` when `rule`'s body (after peeling top-level `for` quantifiers and an optional
/// `when` guard) is literally an explicit prohibition (`forbid true` or `assert false`), as
/// distinct from an assertion whose body happens to contradict its own `when` guard (e.g.,
/// `when t.x > 10 assert t.x < 5`).
fn is_explicit_prohibition(rule: &crate::merger::MergedRule) -> bool {
    let mut inner = &rule.formula;
    for _ in 0..rule.for_vars.len() {
        if let siv_ir::ir::CoreFormula::Forall { body, .. } = inner {
            inner = body.as_ref();
        } else {
            break;
        }
    }
    if rule.when_guard.is_some()
        && let siv_ir::ir::CoreFormula::Implies(_, rhs) = inner
    {
        inner = rhs.as_ref();
    }
    matches!(inner, siv_ir::ir::CoreFormula::BoolLit(false))
        || matches!(
            inner,
            siv_ir::ir::CoreFormula::Not(b)
                if matches!(b.as_ref(), siv_ir::ir::CoreFormula::BoolLit(true))
        )
}

/// Returns `true` when L1 bindings allow a single slot to belong to multiple distinct root
/// entities (either through a multi-root `BoundClass` or a cross-root `BoundRelation`).
fn has_multi_root_overlap(model: &MergedModel) -> bool {
    fn root_of<'a>(model: &'a MergedModel, ty: &'a str) -> &'a str {
        model
            .env
            .root_entity
            .get(ty)
            .map(String::as_str)
            .unwrap_or(ty)
    }
    let bc_overlap = model.bound_classes.iter().any(|bc| {
        let roots: BTreeSet<&str> = bc.targets.iter().map(|t| root_of(model, t)).collect();
        roots.len() > 1
    });
    let rel_overlap = model.bound_relations.iter().any(|br| {
        root_of(model, &br.source_receiver) != root_of(model, &br.target_receiver)
            || br
                .source_params
                .iter()
                .zip(br.target_params.iter())
                .any(|(s, t)| root_of(model, s) != root_of(model, t))
    });
    bc_overlap || rel_overlap
}

/// Number of named assertions (rules, binder axioms, relation bindings, ...) in an unsat core.
/// Exception toggles are not named, so they never appear in (nor inflate) a core.
fn core_contributor_count(core: &[String]) -> usize {
    core.len()
}

fn inconclusive_finding(subject: &str, desc: &str, cfg: &SolverConfig) -> AnalysisFinding {
    AnalysisFinding {
        kind: FindingKind::Inconclusive,
        severity: FindingSeverity::Error,
        subject: subject.to_string(),
        message: format!(
            "Solver returned 'unknown' for {desc} (scope={}, timeout_ms={})",
            cfg.scope, cfg.timeout_ms
        ),
        unsat_core: Vec::new(),
    }
}

/// The variables whose tuples make up a rule's evaluation domain: its `for` variables, or, for a
/// global rule (no `for`), the universal quantifiers its formula opens with (`assert acyclic(r)`
/// desugars to `forall x: T. ...`). This is the domain the declarative SQL oracle counts as
/// `entities_evaluated`, so a positive world must contain at least one such tuple: a world
/// without any `T` satisfies a global `forall x: T` rule vacuously.
fn evaluation_domain(rule: &crate::merger::MergedRule) -> Vec<(String, String)> {
    if !rule.for_vars.is_empty() {
        return rule.for_vars.clone();
    }
    let mut vars = Vec::new();
    let mut f = &rule.formula;
    while let siv_ir::ir::CoreFormula::Forall { var, ty, body } = f {
        vars.push((var.clone(), ty.clone()));
        f = body.as_ref();
    }
    vars
}

/// Query 4 (ADR-008 / ADR-007): synthesizes up to `max_models` *observably distinct* concrete
/// models satisfying (`negate_rules == false`) or violating (`negate_rules == true`) the merged
/// model.
///
/// * **Positive worlds are non-vacuous:** besides satisfying every rule, each positive world must
///   exercise every rule's evaluation domain at least once, i.e. `exists for_vars: when` (or, for
///   a rule without a `when` guard, at least one tuple of the `for` domain). A world in which the
///   guard never holds satisfies the rule vacuously and says nothing about a Back-end.
/// * **Negative worlds** violate at least one rule, which already implies a violating tuple.
/// * **Blocking is over the observable projection only:** after each model, the next one must
///   differ in the membership of some type slot, in a relation between *live* slots, or in the
///   presence/value of an attribute of a *live* slot (see [`observable_blocking_clause`]).
///   Constants of non-live slots never reach a Back-end and must not make two worlds "distinct".
/// * Live slots of every root entity type form a prefix (`in_T_{i+1} => in_T_i`). Rules cannot
///   name slot indices, so every world is isomorphic to one that satisfies this; the constraint
///   only removes relabelings of the same world.
pub fn synthesize_models(
    model: &MergedModel,
    max_models: usize,
    negate_rules: bool,
    cfg: &SolverConfig,
) -> Result<Vec<SynthesisModel>> {
    cfg.validate()?;
    let mut enc = SmtEncoder::new(model, cfg.scope);
    let prelude = enc.emit_prelude()?;

    let mut rule_exprs = Vec::new();
    for rule in &model.rules {
        rule_exprs.push(enc.encode_rule(rule)?);
    }
    let mut exercise_exprs = Vec::new();
    if !negate_rules {
        for rule in &model.rules {
            exercise_exprs.push(enc.encode_exists_tuple(
                &evaluation_domain(rule),
                None,
                rule.when_guard.as_ref(),
            )?);
        }
    }
    let extra_decls = enc.take_pending_decls();

    // Require at least one non-empty entity instance to avoid trivial empty witnesses
    let mut non_empty = Vec::new();
    // Symmetry breaking: live slots of each root entity type form a prefix — only sound when slots
    // cannot belong to multiple distinct root entities (e.g., L0 or non-overlapping L1 bindings).
    let emit_prefix_axioms = !has_multi_root_overlap(model);
    let mut prefix_axioms = Vec::new();
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for i in 0..cfg.scope {
                non_empty.push(in_sym(&ent.canonical, i));
                if emit_prefix_axioms && i > 0 {
                    prefix_axioms.push(format!(
                        "(=> {} {})",
                        in_sym(&ent.canonical, i),
                        in_sym(&ent.canonical, i - 1)
                    ));
                }
            }
        }
    }

    let mut z3 = Z3Session::start(cfg)?;
    z3.send(&prelude)?;
    z3.send(&extra_decls)?;
    for idx in 0..model.exceptions.len() {
        z3.send(&format!("(assert {})", exc_toggle_sym(idx)))?;
    }
    if !non_empty.is_empty() {
        z3.send(&format!("(assert {})", smt_or(&non_empty)))?;
    }
    for axiom in &prefix_axioms {
        z3.send(&format!("(assert {axiom})"))?;
    }

    if negate_rules {
        let conj = crate::smt::smt_and(&rule_exprs);
        z3.send(&format!("(assert (not {conj}))"))?;
    } else {
        for expr in &rule_exprs {
            z3.send(&format!("(assert {expr})"))?;
        }
        for expr in &exercise_exprs {
            z3.send(&format!("(assert {expr})"))?;
        }
    }

    let mut results = Vec::new();
    for _ in 0..max_models {
        match z3.check_sat()? {
            SatStatus::Sat => {}
            SatStatus::Unsat => break,
            SatStatus::Unknown => {
                return Err(crate::error::SolverError::Inconclusive {
                    context: "model synthesis".to_string(),
                    scope: cfg.scope,
                    timeout_ms: cfg.timeout_ms,
                });
            }
        }
        let assignments = observe_world(&mut z3, model, cfg.scope)?;
        let blocking = observable_blocking_clause(model, cfg.scope, &assignments);
        results.push(SynthesisModel { assignments });
        match blocking {
            Some(clause) => z3.send(&format!("(assert {clause})"))?,
            None => break,
        }
    }

    Ok(results)
}

/// Reads the observable projection of the current model with `(get-value ...)` instead of
/// dumping the whole model: first the membership of every `(type, slot)`, then (for live slots
/// only) presence flags and field values, and the relation tuples between live slots. Symbols are
/// requested in a deterministic order (metamodels, entities, fields, slots all iterate ordered
/// maps). The result keeps the `symbol -> value` shape consumed by [`observable_blocking_clause`]
/// and by the L2 decoder (`siv_l2::synth::z3_model_to_facts`); symbols not requested (attributes,
/// presence flags and relations of non-live slots) are absent and decode as `false`/`0`, exactly
/// as before for constants Z3 left out of its model.
fn observe_world(
    z3: &mut Z3Session,
    model: &MergedModel,
    scope: usize,
) -> Result<BTreeMap<String, String>> {
    let membership = membership_symbols(model, scope);
    let mut assignments = z3.get_values(&membership)?;
    let detail = live_detail_symbols(model, scope, &assignments);
    assignments.extend(z3.get_values(&detail)?);
    Ok(assignments)
}

fn is_true(assignments: &BTreeMap<String, String>, sym: &str) -> bool {
    assignments.get(sym).map(String::as_str) == Some("true")
}

/// `in_<type>_<slot>` for every entity and subset of every metamodel.
pub fn membership_symbols(model: &MergedModel, scope: usize) -> Vec<String> {
    let mut syms = Vec::new();
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for slot in 0..scope {
                syms.push(in_sym(&ent.canonical, slot));
            }
        }
        for sub in mm.subsets.values() {
            for slot in 0..scope {
                syms.push(in_sym(&sub.canonical, slot));
            }
        }
    }
    syms
}

/// Symbols whose value matters once the memberships are known: presence flags and values of the
/// fields of live root-entity slots (a slot is live when its entity, or a subset of it, holds it),
/// and relation variables between live endpoints. Mirrors what [`observable_blocking_clause`] and
/// the L2 decoder read.
pub fn live_detail_symbols(
    model: &MergedModel,
    scope: usize,
    membership: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut live_roots: BTreeSet<(String, usize)> = BTreeSet::new();
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for slot in 0..scope {
                if is_true(membership, &in_sym(&ent.canonical, slot)) {
                    live_roots.insert((ent.canonical.clone(), slot));
                }
            }
        }
        for sub in mm.subsets.values() {
            let root = model
                .env
                .root_entity
                .get(&sub.canonical)
                .cloned()
                .unwrap_or_else(|| sub.canonical.clone());
            for slot in 0..scope {
                if is_true(membership, &in_sym(&sub.canonical, slot)) {
                    live_roots.insert((root.clone(), slot));
                }
            }
        }
    }

    let mut syms = Vec::new();
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for slot in 0..scope {
                if !live_roots.contains(&(ent.canonical.clone(), slot)) {
                    continue;
                }
                for (fname, finfo) in &ent.fields {
                    if finfo.optional {
                        syms.push(has_sym(&ent.canonical, fname, slot));
                    }
                    if matches!(
                        &finfo.ty,
                        Ty::Prim(PrimType::Bool | PrimType::Int | PrimType::String) | Ty::Enum(_)
                    ) {
                        syms.push(attr_sym(&ent.canonical, fname, slot));
                    }
                }
            }
        }
        for rel in &mm.relations {
            if rel.params.len() != 1 {
                continue;
            }
            for tuple in cartesian_slots(scope, 2) {
                if is_true(membership, &in_sym(&rel.receiver, tuple[0]))
                    && is_true(membership, &in_sym(&rel.params[0], tuple[1]))
                {
                    syms.push(rel_sym(&rel.canonical, &tuple));
                }
            }
        }
    }
    syms
}

/// SMT literal asserting that boolean constant `sym` differs from its value `val` in a model.
fn differs_bool(sym: &str, val: bool) -> String {
    if val {
        format!("(not {sym})")
    } else {
        sym.to_string()
    }
}

fn differs_int(sym: &str, val: i64) -> String {
    let lit = if val < 0 {
        format!("(- {})", val.unsigned_abs())
    } else {
        val.to_string()
    };
    format!("(not (= {sym} {lit}))")
}

/// Builds the clause "the next world is observably different from `assignments`" (`None` when
/// the model declares nothing observable).
///
/// The observable projection is exactly what a Back-end can see once the model is decoded into
/// facts: the membership of every `(type, slot)`, every binary relation tuple whose endpoints are
/// both live, and, for every live root-entity slot, the presence of each optional field and the
/// value of each present field. Attributes, presence flags and relations of non-live slots are
/// deliberately excluded; Z3 assigns them arbitrarily, and blocking on them lets the enumeration
/// "differ" without ever changing the world. Missing constants decode as `false`/`0`, as in
/// `siv-l2`'s model decoding.
fn observable_blocking_clause(
    model: &MergedModel,
    scope: usize,
    assignments: &BTreeMap<String, String>,
) -> Option<String> {
    let is_true = |sym: &str| is_true(assignments, sym);
    let int_of = |sym: &str| -> i64 {
        assignments
            .get(sym)
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
    };

    let mut diff = Vec::new();
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for slot in 0..scope {
                let live = is_true(&in_sym(&ent.canonical, slot));
                diff.push(differs_bool(&in_sym(&ent.canonical, slot), live));
                if !live {
                    continue;
                }
                for (fname, finfo) in &ent.fields {
                    if finfo.optional {
                        let hsym = has_sym(&ent.canonical, fname, slot);
                        let present = is_true(&hsym);
                        diff.push(differs_bool(&hsym, present));
                        if !present {
                            continue;
                        }
                    }
                    let asym = attr_sym(&ent.canonical, fname, slot);
                    match &finfo.ty {
                        Ty::Prim(PrimType::Bool) => diff.push(differs_bool(&asym, is_true(&asym))),
                        Ty::Prim(PrimType::Int | PrimType::String) | Ty::Enum(_) => {
                            diff.push(differs_int(&asym, int_of(&asym)));
                        }
                        _ => {}
                    }
                }
            }
        }
        for sub in mm.subsets.values() {
            for slot in 0..scope {
                let sym = in_sym(&sub.canonical, slot);
                diff.push(differs_bool(&sym, is_true(&sym)));
            }
        }
        for rel in &mm.relations {
            // Only binary relations are decoded into facts (see `siv-l2`'s `z3_model_to_facts`).
            if rel.params.len() != 1 {
                continue;
            }
            for tuple in cartesian_slots(scope, 2) {
                let live = is_true(&in_sym(&rel.receiver, tuple[0]))
                    && is_true(&in_sym(&rel.params[0], tuple[1]));
                if live {
                    let rsym = rel_sym(&rel.canonical, &tuple);
                    diff.push(differs_bool(&rsym, is_true(&rsym)));
                }
            }
        }
    }

    if diff.is_empty() {
        None
    } else {
        Some(smt_or(&diff))
    }
}
