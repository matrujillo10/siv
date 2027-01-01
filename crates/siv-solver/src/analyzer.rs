use crate::error::Result;
use crate::merger::MergedModel;
use crate::smt::{SmtEncoder, attr_sym, bc_sym, cartesian_slots, has_sym, in_sym, rel_sym, smt_or};
use crate::z3::{SatStatus, SolverConfig, Z3Session};
use serde::{Deserialize, Serialize};
use siv_ir::ast::{PrimType, ScenarioDecl};
use siv_ir::ir::{previous_base, previous_type};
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
    /// Statically checked declarations, including inactive predicates and fingerprints.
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
/// 3. Dead bound classes & dead rule antecedents (`FAIL` against vacuous truth)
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
    queries: Option<&mut Vec<SolverQueryProfile>>,
) -> Result<AnalysisReport> {
    let mut report = analyze(model, level, cfg, queries, true)?;
    // A static declaration check, independent of Z3 and of any runtime
    // consistency cache. The runner reports inactive usage separately.
    for e in &model.inactive_exceptions {
        report.findings.push(AnalysisFinding {
            kind: FindingKind::InactiveException,
            severity: FindingSeverity::Warn,
            subject: e.id.clone(),
            message: format!(
                "Exception '{}' on line {} has no effect because rule '{}' is disabled (reason: {})",
                e.id, e.line, e.rule_name, e.because
            ),
            unsat_core: Vec::new(),
        });
    }
    Ok(report)
}

/// Check the composed model during a run. Implication between rules is an
/// authoring diagnostic, so only the full analysis runs the redundancy sweep.
pub fn analyze_runtime_l1(
    model: &MergedModel,
    cfg: &SolverConfig,
    queries: Option<&mut Vec<SolverQueryProfile>>,
) -> Result<AnalysisReport> {
    analyze(model, VerificationLevel::L1, cfg, queries, false)
}

fn analyze(
    model: &MergedModel,
    level: VerificationLevel,
    cfg: &SolverConfig,
    mut queries: Option<&mut Vec<SolverQueryProfile>>,
    check_redundancy: bool,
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

    // Only an explicit, unguarded prohibition of a single type authorizes
    // emptiness of that type, its subsets, and classes bound to them.
    let total_bans: Vec<_> = model
        .rules
        .iter()
        .filter_map(|rule| match &rule.for_vars[..] {
            [(_, ty)] if rule.is_prohibition && rule.when_guard.is_none() => Some(ty),
            _ => None,
        })
        .collect();
    // The type environment stores ancestry once. A total ban covers
    // subsets on its own snapshot only.
    let banned = |ty: &str| {
        total_bans
            .iter()
            .any(|parent| match (previous_base(ty), previous_base(parent)) {
                (Some(ty), Some(parent)) => model.env.is_subtype(ty, parent),
                (None, None) => model.env.is_subtype(ty, parent),
                _ => false,
            })
    };

    // Encode probes before taking the encoder's lazy reachability declarations.
    struct AntecedentProbe {
        rule_idx: usize,
        subject: String,
        desc: String,
        rule_label: String,
        probe_smt: String,
    }

    let mut quantified_types: BTreeSet<String> = BTreeSet::new();
    let mut antecedent_probes: Vec<AntecedentProbe> = Vec::new();
    for (rule_idx, rule) in model.rules.iter().enumerate() {
        for (_, vty) in &rule.for_vars {
            quantified_types.insert(vty.clone());
        }
        let rule_label = format!("rule:{}", rule.name);
        if rule.is_prohibition {
            // Testing its antecedent with the prohibition active would
            // reject every prohibition. Probe its negation separately.
            continue;
        }
        if let Some(ref guard) = rule.when_guard {
            // Standalone rule antecedent check
            let probe = enc.encode_exists_tuple(&rule.for_vars, None, Some(guard))?;
            antecedent_probes.push(AntecedentProbe {
                rule_idx,
                subject: rule.name.clone(),
                desc: format!("rule '{}' when-guard", rule.name),
                rule_label: rule_label.clone(),
                probe_smt: probe,
            });

            // A guard is existential over its declared domain. A narrower
            // subset need not witness it. Keep the composition check for
            // cross-root fusions through related types (e.g. golden-set invoices).
            for (vname, vty) in &rule.for_vars {
                let old = previous_base(vty);
                let vty = old.unwrap_or(vty);
                for bc in &model.bound_classes {
                    if old.is_some() && !bc.temporal {
                        continue;
                    }
                    if bc
                        .targets
                        .iter()
                        .any(|t| model.env.is_subtype(t, vty) || model.env.is_subtype(vty, t))
                        && bc
                            .targets
                            .iter()
                            .any(|t| root_of(model, t) != root_of(model, vty))
                    {
                        let previous = old.map(|_| previous_type(&bc.id));
                        let id = previous.as_deref().unwrap_or(&bc.id);
                        let probe = enc.encode_exists_tuple(
                            &rule.for_vars,
                            Some((vname.as_str(), id)),
                            Some(guard),
                        )?;
                        antecedent_probes.push(AntecedentProbe {
                            rule_idx,
                            subject: format!("{} @ {id}", rule.name),
                            desc: format!(
                                "bound class '{}' matching '{}' when-guard",
                                id, rule.name
                            ),
                            rule_label: rule_label.clone(),
                            probe_smt: probe,
                        });
                    }
                }
            }
        } else if rule.for_vars.len() > 1 {
            // Unconditional multi-variable rule: ensure a non-empty tuple of all `for` vars can coexist
            let probe = enc.encode_exists_tuple(&rule.for_vars, None, None)?;
            antecedent_probes.push(AntecedentProbe {
                rule_idx,
                subject: rule.name.clone(),
                desc: format!("rule '{}' quantified domain", rule.name),
                rule_label,
                probe_smt: probe,
            });
        }
    }

    let mut groups = Vec::new();
    let temporal = model.has_temporal_rules();
    for bc in &model.bound_classes {
        let mut probe = |id: String, waived| {
            let any = (0..cfg.scope).map(|i| bc_sym(&id, i)).collect::<Vec<_>>();
            groups.push((FindingKind::DeadBoundClass, id, smt_or(&any), waived));
        };
        probe(bc.id.clone(), bc.targets.iter().any(|t| banned(t)));
        if temporal && bc.temporal {
            probe(
                previous_type(&bc.id),
                bc.targets.iter().any(|t| banned(&previous_type(t))),
            );
        }
    }
    for ty in quantified_types {
        let any = (0..cfg.scope).map(|i| in_sym(&ty, i)).collect::<Vec<_>>();
        groups.push((
            FindingKind::VacuousType,
            ty.clone(),
            smt_or(&any),
            banned(&ty),
        ));
    }

    let extra_decls = enc.take_pending_decls();

    let mut z3 = Z3Session::start(cfg)?;
    z3.send(&prelude)?;
    z3.send(&extra_decls)?;

    let mut findings = Vec::new();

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

    // Domain alone must admit a violation of each prohibition. No other
    // rule (or exception) can mask a contradictory selection here. When
    // only the other rules prevent a violation, redundancy handles it.
    for (rule, (_, _, expr)) in model.rules.iter().zip(&encoded_rules) {
        if !rule.is_prohibition {
            continue;
        }
        let start = enabled.then(Instant::now);
        z3.push()?;
        z3.send(&format!("(assert (not {expr}))"))?;
        match check(&mut z3, start, "prohibition_domain", &rule.name)? {
            SatStatus::Unsat => findings.push(AnalysisFinding {
                kind: FindingKind::DeadAntecedent,
                severity: FindingSeverity::Fail,
                subject: rule.name.clone(),
                message: format!("Prohibition '{}' cannot match any tuple in its declared domain within scope {}", rule.name, cfg.scope),
                unsat_core: z3.get_unsat_core()?.into_iter().map(|s| enc.human_label(&s)).collect(),
            }),
            SatStatus::Unknown => findings.push(inconclusive_finding(&rule.name, "prohibition domain", cfg)),
            SatStatus::Sat => {}
        }
        z3.pop()?;
    }

    // Base frame with all rules asserted without project exceptions
    let start = enabled.then(Instant::now);
    z3.push()?;
    for (smt_name, _, smt_expr) in &encoded_rules {
        z3.send(&format!("(assert (! {smt_expr} :named {smt_name}))"))?;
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
                exceptions_checked: model.exception_count,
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
                exceptions_checked: model.exception_count,
                findings,
            });
        }
        SatStatus::Sat => {}
    }

    // Permission belongs to the rule. Neither actual baselines nor project
    // exceptions are premises for reachability or redundancy.
    let eligible = |name: &str| model.env.rules.get(name).is_some_and(|s| s.allow_baseline);
    // Probe the full policy first. Recheck blocked selections without bans,
    // then retry only explicit guards blocked by another eligible rule.
    #[derive(PartialEq)]
    enum Frame {
        Full,
        Ordinary,
        GuardRetry,
    }
    let mut blocked = BTreeMap::new();
    let mut retry = BTreeSet::new();
    let has_prohibitions = model.rules.iter().any(|r| r.is_prohibition);
    for frame in [Frame::Full, Frame::Ordinary, Frame::GuardRetry] {
        if frame == Frame::Ordinary && !has_prohibitions {
            continue;
        }
        if frame == Frame::GuardRetry && retry.is_empty() {
            break;
        }
        if frame != Frame::Full {
            z3.push()?;
            for (rule, (name, _, expr)) in model.rules.iter().zip(&encoded_rules) {
                if !rule.is_prohibition && (frame != Frame::GuardRetry || !eligible(&rule.name)) {
                    z3.send(&format!("(assert (! {expr} :named {name}))"))?;
                }
            }
        }
        // --- Query 3b: Dead Rule Antecedents (and BoundClass x When-Guard intersections) ---
        for (idx, probe) in antecedent_probes.iter().enumerate() {
            if (frame == Frame::Ordinary && !blocked.contains_key(&idx))
                || (frame == Frame::GuardRetry && !retry.contains(&idx))
            {
                continue;
            }
            let start = enabled.then(Instant::now);
            z3.push()?;
            let rule = &model.rules[probe.rule_idx];
            if frame == Frame::GuardRetry && eligible(&rule.name) {
                // A rule's own permission cannot excuse a self-contradiction.
                let (name, _, expr) = &encoded_rules[probe.rule_idx];
                z3.send(&format!("(assert (! {expr} :named {name}))"))?;
            }
            z3.send(&format!("(assert {})", probe.probe_smt))?;
            match check(&mut z3, start, "antecedent", &probe.subject)? {
                SatStatus::Unsat => {
                    let core: Vec<String> = z3
                        .get_unsat_core()?
                        .into_iter()
                        .map(|s| enc.human_label(&s))
                        .collect();
                    if has_prohibitions && frame == Frame::Full {
                        blocked.insert(idx, core);
                        z3.pop()?;
                        continue;
                    }
                    if frame != Frame::GuardRetry
                        && rule.when_guard.is_some()
                        && core.iter().any(|label| {
                            label != &probe.rule_label
                                && label.strip_prefix("rule:").is_some_and(eligible)
                        })
                    {
                        retry.insert(idx);
                        // Keep the full core for the obligation check below.
                        blocked.entry(idx).or_insert(core);
                        z3.pop()?;
                        continue;
                    }
                    blocked.remove(&idx);
                    let message = if core.is_empty() {
                        format!(
                            "Self-contradictory guard on {}: no instance can ever satisfy this condition (within scope {})",
                            probe.desc, cfg.scope
                        )
                    } else if core.as_slice() == std::slice::from_ref(&probe.rule_label) {
                        format!(
                            "Self-contradictory rule on {}: within scope {}, no instance can satisfy both this condition and the rule's own body. If every selected tuple must violate the policy, declare a 'prohibition rule'",
                            probe.desc, cfg.scope
                        )
                    } else {
                        let constraints = match frame {
                            Frame::Full => "all active rules",
                            Frame::Ordinary => "the ordinary rules",
                            Frame::GuardRetry => {
                                "the rule and ordinary rules that disallow baselines"
                            }
                        };
                        format!(
                            "Conflict on {}: within scope {}, no instance can satisfy both this condition and {constraints}",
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
                SatStatus::Unknown => {
                    blocked.remove(&idx);
                    findings.push(inconclusive_finding(&probe.subject, &probe.desc, cfg));
                }
                SatStatus::Sat => {}
            }
            z3.pop()?;
        }

        // Every type and bound class must still admit an instance under all
        // ordinary rules, even when some of those rules allow baselines.
        for (kind, subject, expr, waived) in &groups {
            if frame == Frame::GuardRetry || *waived != (frame == Frame::Ordinary) {
                continue;
            }
            let (label, query) = if *kind == FindingKind::DeadBoundClass {
                ("Bound class", "bound_class")
            } else {
                ("Quantified type", "quantified_type")
            };
            let start = enabled.then(Instant::now);
            z3.push()?;
            z3.send(&format!("(assert {expr})"))?;
            match check(&mut z3, start, query, subject)? {
                SatStatus::Unsat => findings.push(AnalysisFinding {
                    kind: *kind,
                    severity: FindingSeverity::Fail,
                    subject: subject.clone(),
                    message: format!("{label} '{subject}' is impossible within scope {} (vacuous truth): no instance can satisfy the constraints", cfg.scope),
                    unsat_core: z3.get_unsat_core()?.into_iter().map(|s| enc.human_label(&s)).collect(),
                }),
                SatStatus::Unknown => findings.push(inconclusive_finding(subject, &format!("{label} '{subject}' non-vacuity"), cfg)),
                SatStatus::Sat => {}
            }
            z3.pop()?;
        }
        z3.pop()?;
    }

    // A guard made unreachable by another rule can still be valid. If
    // removing the rule under test restores its guard, its own obligation
    // conflicts with the full policy, even if the global model is satisfiable.
    for (idx, core) in blocked {
        let probe = &antecedent_probes[idx];
        if !core.contains(&probe.rule_label) {
            continue;
        }
        let start = enabled.then(Instant::now);
        z3.push()?;
        for (j, (_, _, expr)) in encoded_rules.iter().enumerate() {
            if j != probe.rule_idx {
                z3.send(&format!("(assert {expr})"))?;
            }
        }
        z3.send(&format!("(assert {})", probe.probe_smt))?;
        match check(&mut z3, start, "antecedent_without_rule", &probe.subject)? {
            SatStatus::Sat => findings.push(AnalysisFinding {
                kind: FindingKind::DeadAntecedent,
                severity: FindingSeverity::Fail,
                subject: probe.subject.clone(),
                message: format!("Conflict on {}: within scope {}, the selection becomes reachable only after removing the rule's obligation", probe.desc, cfg.scope),
                unsat_core: core,
            }),
            SatStatus::Unknown => findings.push(inconclusive_finding(&probe.subject, &probe.desc, cfg)),
            SatStatus::Unsat => {}
        }
        z3.pop()?;
    }

    // --- Query 2: Redundancy Sweep (only if there are >= 2 rules and no FAIL/ERROR findings) ---
    let has_conflicts = findings
        .iter()
        .any(|f| matches!(f.severity, FindingSeverity::Fail | FindingSeverity::Error));
    if check_redundancy && !has_conflicts && encoded_rules.len() >= 2 {
        // Share closed formulas within this sweep. Keep :named labels on the
        // individual assertions so the unsat core still identifies each rule.
        // A project can tolerate existing violations of a baseline-eligible
        // rule. It cannot justify removing another obligation, such as a
        // temporal ratchet. Keep it as a candidate, and in all consistency
        // checks above. This depends only on the author's declaration.
        let mut premises = Vec::new();
        for (idx, (name, rule, expr)) in encoded_rules.iter().enumerate() {
            z3.send(&format!("(define-fun siv_sweep_{idx} () Bool {expr})"))?;
            if !eligible(rule) {
                premises.push((idx, name));
            }
        }
        for (i, (_, candidate, _)) in encoded_rules.iter().enumerate() {
            let start = enabled.then(Instant::now);
            z3.push()?;
            for &(j, name) in &premises {
                if j != i {
                    z3.send(&format!("(assert (! siv_sweep_{j} :named {name}))"))?;
                }
            }
            z3.send(&format!("(assert (not siv_sweep_{i}))"))?;
            match check(&mut z3, start, "redundancy", candidate)? {
                SatStatus::Unsat => {
                    findings.push(AnalysisFinding {
                        kind: FindingKind::RedundantRule,
                        severity: FindingSeverity::Warn,
                        subject: candidate.clone(),
                        message: format!(
                            "Rule '{}' is already implied by the remaining rules that disallow baselines (within scope {})",
                            candidate, cfg.scope
                        ),
                        unsat_core: z3.get_unsat_core()?.into_iter().map(|s| enc.human_label(&s)).collect(),
                    });
                }
                SatStatus::Unknown => {
                    // An unknown implication cannot establish redundancy.
                    // Consistency was determined independently above.
                    let mut warning = inconclusive_finding(
                        candidate,
                        &format!("redundancy check for rule '{}'", candidate),
                        cfg,
                    );
                    warning.severity = FindingSeverity::Warn;
                    findings.push(warning);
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
        exceptions_checked: model.exception_count,
        findings,
    })
}

/// Query 5 (ADR-008): Derived Obligations — checks whether a concrete `.siv` `scenario`
/// can exist under all active rules + Binder (`siv check --can-exist`).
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

fn root_of<'a>(model: &'a MergedModel, ty: &'a str) -> &'a str {
    model
        .env
        .root_entity
        .get(ty)
        .map(String::as_str)
        .unwrap_or(ty)
}

/// Returns `true` when L1 bindings allow a single slot to belong to multiple distinct root
/// entities (either through a multi-root `BoundClass` or a cross-root `BoundRelation`).
fn has_multi_root_overlap(model: &MergedModel) -> bool {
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
/// * **Ordinary positive worlds are non-vacuous:** besides satisfying every rule, each positive world must
///   exercise every ordinary rule's evaluation domain at least once, i.e. `exists for_vars: when` (or, for
///   a rule without a `when` guard, at least one tuple of the `for` domain). A world in which the
///   guard never holds satisfies an ordinary rule vacuously. For a prohibition this absence is required.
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
            if rule.is_prohibition {
                continue;
            }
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
    // Prefixing both versions can force an addition and a deletion into a
    // single (paired) slot. Distinct temporal identities need disjoint slots.
    let temporal = model.has_temporal_rules();
    let emit_prefix_axioms = !temporal && !has_multi_root_overlap(model);
    let mut prefix_axioms = Vec::new();
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for i in 0..cfg.scope {
                non_empty.push(in_sym(&ent.canonical, i));
                if temporal {
                    non_empty.push(in_sym(&previous_type(&ent.canonical), i));
                }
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
    let absence_allowed = !negate_rules && model.rules.iter().any(|r| r.is_prohibition);
    if !non_empty.is_empty() && !absence_allowed {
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
        let mut assignments = observe_world(&mut z3, model, cfg.scope)?;
        let (mut diff, codes) = observable_blocking_clause(model, cfg.scope, &assignments);
        // Equal IDs denote the same string. Its text signature is observable
        // only when that ID belongs to a live, present string field.
        let symbols = enc.text_symbols(&codes);
        if !symbols.is_empty() {
            let responses = z3.get_values(&symbols)?;
            for name in symbols {
                let value = responses
                    .get(&name)
                    .and_then(|v| v.parse::<bool>().ok())
                    .ok_or_else(|| crate::SolverError::ProtocolError {
                        output: format!("missing or invalid text bit {name}"),
                    })?;
                diff.push(differs_bool(&name, value));
            }
            assignments.extend(responses);
        }
        results.push(SynthesisModel { assignments });
        if diff.is_empty() {
            break;
        }
        z3.send(&format!("(assert {})", smt_or(&diff)))?;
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
    let temporal = model.has_temporal_rules();
    let mut syms = Vec::new();
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for slot in 0..scope {
                syms.push(in_sym(&ent.canonical, slot));
                if temporal {
                    syms.push(in_sym(&previous_type(&ent.canonical), slot));
                }
            }
        }
        for sub in mm.subsets.values() {
            for slot in 0..scope {
                syms.push(in_sym(&sub.canonical, slot));
                if temporal {
                    syms.push(in_sym(&previous_type(&sub.canonical), slot));
                }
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
    let temporal = model.has_temporal_rules();
    if temporal {
        for slot in 0..scope {
            syms.push(format!("modified_{slot}"));
        }
    }
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            let previous = temporal.then(|| previous_type(&ent.canonical));
            for root in std::iter::once(ent.canonical.as_str()).chain(previous.as_deref()) {
                for slot in 0..scope {
                    let live = if root == ent.canonical {
                        live_roots.contains(&(ent.canonical.clone(), slot))
                    } else {
                        is_true(membership, &in_sym(root, slot))
                    };
                    if !live {
                        continue;
                    }
                    for (fname, finfo) in &ent.fields {
                        if finfo.optional {
                            syms.push(has_sym(root, fname, slot));
                        }
                        if matches!(
                            &finfo.ty,
                            Ty::Prim(PrimType::Bool | PrimType::Int | PrimType::String)
                                | Ty::Enum(_)
                        ) {
                            syms.push(attr_sym(root, fname, slot));
                        }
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

/// Returns disjuncts for the clause "the next world is observably different
/// from `assignments`" and the string IDs that contribute to the world.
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
) -> (Vec<String>, BTreeSet<i64>) {
    let mut codes = BTreeSet::new();
    let is_true = |sym: &str| is_true(assignments, sym);
    let int_of = |sym: &str| -> i64 {
        assignments
            .get(sym)
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
    };

    let mut diff = Vec::new();
    let temporal = model.has_temporal_rules();
    if temporal {
        for slot in 0..scope {
            let sym = format!("modified_{slot}");
            diff.push(differs_bool(&sym, is_true(&sym)));
        }
    }
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            let previous = temporal.then(|| previous_type(&ent.canonical));
            for root in std::iter::once(ent.canonical.as_str()).chain(previous.as_deref()) {
                for slot in 0..scope {
                    let live = is_true(&in_sym(root, slot));
                    diff.push(differs_bool(&in_sym(root, slot), live));
                    if !live {
                        continue;
                    }
                    for (fname, finfo) in &ent.fields {
                        if finfo.optional {
                            let hsym = has_sym(root, fname, slot);
                            let present = is_true(&hsym);
                            diff.push(differs_bool(&hsym, present));
                            if !present {
                                continue;
                            }
                        }
                        let asym = attr_sym(root, fname, slot);
                        match &finfo.ty {
                            Ty::Prim(PrimType::Bool) => {
                                diff.push(differs_bool(&asym, is_true(&asym)))
                            }
                            Ty::Prim(PrimType::Int | PrimType::String) | Ty::Enum(_) => {
                                let value = int_of(&asym);
                                if finfo.ty == Ty::Prim(PrimType::String) {
                                    codes.insert(value);
                                }
                                diff.push(differs_int(&asym, value));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        for sub in mm.subsets.values() {
            for slot in 0..scope {
                let sym = in_sym(&sub.canonical, slot);
                diff.push(differs_bool(&sym, is_true(&sym)));
                if temporal {
                    let prior = in_sym(&previous_type(&sub.canonical), slot);
                    diff.push(differs_bool(&prior, is_true(&prior)));
                }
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

    (diff, codes)
}
