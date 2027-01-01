//! Z3 world synthesis and the SMT <-> SQL cross-check: every synthesized world is evaluated by
//! the declarative SQL oracle and compared against what the Z3 encoding asserted about it.

use super::oracle::{eval_single_rule_on_facts, reject_undecided_oracle};
use super::report::{MAX_DIFF_SCOPE, MIN_DIFF_SCOPE};
use super::ruleset::CertifyCtx;
use super::tally::Tally;
use crate::error::Result;
use crate::render::{render_facts, render_rule};
use crate::synth::{SynthesizedFacts, z3_model_to_facts};
use siv_ir::fact::FactRecord;
use siv_ir::verdict::{BackendVerdict, VerdictStatus};
use siv_solver::merger::{MergedModel, MergedRule};
use siv_solver::{SolverConfig, synthesize_models};
use std::collections::BTreeSet;

/// Which side of the rule the SMT encoding claims a synthesized world is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorldPolarity {
    /// A model of the rule that exercises its guard.
    Positive,
    /// A counter-model of the rule.
    Negative,
}

/// A world to compare the Back-end on. `polarity` is `Some` only for Z3 worlds, whose SMT-side
/// verdict is known and cross-checked against the SQL oracle.
pub(super) struct World {
    pub(super) source: String,
    pub(super) facts: Vec<FactRecord>,
    pub(super) previous: Option<crate::scenario::PreviousFacts>,
    pub(super) binder: siv_ir::ir::ResolvedBinder,
    pub(super) polarity: Option<WorldPolarity>,
}

/// SMT <-> SQL cross-check of one Z3 world: returns why the declarative SQL oracle's verdict
/// contradicts what the Z3 encoding asserted about the world, if it does.
///
/// * a positive world must `PASS` the rule and, unless a prohibition, exercise its guard (when the SQL coverage is
///   known: `entities_evaluated == Some(0)` means no `for` tuple satisfies the `when` guard);
/// * a negative world must `FAIL` the rule.
pub(super) fn cross_check_world(
    polarity: WorldPolarity,
    is_prohibition: bool,
    oracle: &BackendVerdict,
) -> Option<String> {
    match polarity {
        WorldPolarity::Positive => {
            if oracle.status != VerdictStatus::Pass {
                Some(format!(
                    "Z3 says the world satisfies the rule, the SQL oracle says {}",
                    oracle.status
                ))
            } else if !is_prohibition && oracle.entities_evaluated == Some(0) {
                Some(
                    "Z3 says the world exercises the rule's guard, but the SQL oracle finds no tuple of the `for` domain satisfying the `when` guard"
                        .to_string(),
                )
            } else {
                None
            }
        }
        WorldPolarity::Negative => {
            if oracle.status != VerdictStatus::Fail {
                Some(format!(
                    "Z3 says the world violates the rule, the SQL oracle says {}",
                    oracle.status
                ))
            } else {
                None
            }
        }
    }
}

/// Order-independent identity of a world: two worlds with the same facts are the same world.
pub(super) fn world_key(facts: &[FactRecord]) -> String {
    let mut lines: Vec<String> = facts
        .iter()
        .map(|f| serde_json::to_string(f).unwrap_or_else(|_| format!("{f:?}")))
        .collect();
    lines.sort();
    lines.join("\n")
}

/// Synthesizes the Z3 worlds of a single rule: for each polarity, up to `synth_count` observably
/// distinct worlds drawn round-robin from every scope `k` in `2..=min(5, solver scope)`.
pub(super) fn synthesize_worlds(
    single_model: &MergedModel,
    solver_cfg: &SolverConfig,
    synth_count: usize,
    seen: &mut BTreeSet<String>,
) -> Result<Vec<World>> {
    let mut worlds = Vec::new();
    if synth_count == 0 {
        return Ok(worlds);
    }
    let max_scope = solver_cfg.scope.min(MAX_DIFF_SCOPE);
    for (negate, polarity, label) in [
        (false, WorldPolarity::Positive, "positive"),
        (true, WorldPolarity::Negative, "negative"),
    ] {
        let mut per_scope: Vec<(usize, Vec<SynthesizedFacts>)> = Vec::new();
        for scope in MIN_DIFF_SCOPE..=max_scope {
            let cfg = SolverConfig {
                binary: solver_cfg.binary.clone(),
                scope,
                timeout_ms: solver_cfg.timeout_ms,
            };
            let models = synthesize_models(single_model, synth_count, negate, &cfg)?;
            per_scope.push((
                scope,
                models
                    .iter()
                    .map(|m| z3_model_to_facts(single_model, scope, m))
                    .collect::<siv_solver::Result<Vec<_>>>()?,
            ));
        }
        let mut picked = 0usize;
        'rounds: for round in 0..synth_count {
            for (scope, list) in &per_scope {
                let Some(facts) = list.get(round) else {
                    continue;
                };
                let mut key = world_key(&facts.records);
                if let Some(previous) = &facts.previous {
                    key = serde_json::to_string(&(
                        key,
                        world_key(&previous.records),
                        &previous.pairs,
                    ))
                    .expect("string world key");
                }
                if !seen.insert(key) {
                    continue;
                }
                worlds.push(World {
                    source: format!("z3:{label}@{scope}#{picked}"),
                    facts: facts.records.clone(),
                    previous: facts.previous.clone(),
                    binder: facts.binder.clone(),
                    polarity: Some(polarity),
                });
                picked += 1;
                if picked == synth_count {
                    break 'rounds;
                }
            }
        }
    }
    Ok(worlds)
}

/// Evaluates `world` with the rule's declarative SQL oracle and, for Z3 worlds, cross-checks
/// that verdict against what the Z3 encoding asserted (SMT <-> SQL). Returns the oracle verdict
/// when the world may be used to judge a Back-end; `None` when the two oracles disagree, which
/// is recorded as a `SEMANTICS_MISMATCH` (an internal `siv` error: the oracle is what is in
/// doubt, so the world is neither compared against any Back-end nor counted as tested).
pub(super) fn oracle_checked_world(
    ctx: &CertifyCtx<'_>,
    single_model: &MergedModel,
    rule: &MergedRule,
    rule_summary: &str,
    world: &World,
    tally: &mut Tally,
) -> Result<Option<BackendVerdict>> {
    let mut oracle = eval_single_rule_on_facts(
        ctx.env,
        single_model,
        rule,
        rule_summary,
        &world.facts,
        &world.binder,
        world.previous.as_ref(),
    )?;
    if oracle.status == VerdictStatus::Error {
        // The runner evaluates `Int` arithmetic exactly over `i64` and answers `ERROR` when an
        // intermediate result leaves that range, while Z3 reasons over mathematical integers:
        // this is the one documented, intentional difference (never a wrong PASS/FAIL), not a
        // semantics mismatch. Such a world cannot judge a Back-end, so it is neither compared
        // nor counted as tested.
        return match &oracle.error {
            Some(d) if d.kind == siv_ir::verdict::ErrorKind::IntegerOverflow => Ok(None),
            _ => reject_undecided_oracle(&oracle).map(|()| None),
        };
    }
    let Some(polarity) = world.polarity else {
        return Ok(Some(oracle));
    };
    if let Some(tamper) = ctx.oracle_tamper {
        oracle = tamper(&world.source, oracle);
    }
    if let Some(reason) = cross_check_world(polarity, rule.is_prohibition, &oracle) {
        let detail = format!(
            "SMT/SQL semantics mismatch (internal siv error, not attributable to the Back-end): {reason}\n{}\nworld ({} facts):\n{}",
            render_rule(rule),
            world.facts.len(),
            render_facts(&world.facts)
        );
        tally.record_semantics_mismatch(world.source.clone(), oracle.status, detail);
        return Ok(None);
    }
    match polarity {
        WorldPolarity::Positive => {
            tally.positive_tested += 1;
            // Use the SQL domain, including implicit subjects and existential witnesses.
            // A global aggregate has no count, even when the world is a valid PASS.
            tally.positive_coverage_kind = Some(oracle.coverage_kind);
            if oracle.entities_evaluated.is_some_and(|n| n > 0) {
                tally.positive_exercising_guard += 1;
            }
        }
        WorldPolarity::Negative => tally.negative_tested += 1,
    }
    Ok(Some(oracle))
}

/// Cross-checks the Z3 worlds of a rule that has no custom Back-end. A declarative rule is
/// `declarative_exact` because the SQL evaluation *is* its semantics; that claim is only as good
/// as the agreement between that evaluation and the Z3 encoding used by L0/L1, which this
/// verifies on the same synthesized worlds.
pub(super) fn cross_check_declarative_rule(
    ctx: &CertifyCtx<'_>,
    rule: &MergedRule,
) -> Result<Tally> {
    let single_model = single_rule_model(ctx.merged, rule);
    let summary = ctx
        .summaries
        .get(&rule.name)
        .map(String::as_str)
        .unwrap_or("");
    let mut tally = Tally::default();
    let mut seen = BTreeSet::new();
    let worlds = synthesize_worlds(&single_model, ctx.solver_cfg, ctx.synth_count, &mut seen)?;
    for world in &worlds {
        oracle_checked_world(ctx, &single_model, rule, summary, world, &mut tally)?;
    }
    Ok(tally)
}

pub(super) fn single_rule_model(merged: &MergedModel, rule: &MergedRule) -> MergedModel {
    MergedModel {
        env: merged.env.clone(),
        rules: vec![rule.clone()],
        bound_classes: Vec::new(),
        bound_relations: Vec::new(),
        exceptions: Vec::new(),
        exception_count: 0,
        inactive_exceptions: Vec::new(),
        opaque_rules: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::certifier::tally::tests::oracle;
    use std::collections::BTreeMap;

    #[test]
    fn cross_check_accepts_agreeing_oracles() {
        let pos = oracle(VerdictStatus::Pass, Some(2));
        let neg = oracle(VerdictStatus::Fail, Some(1));
        assert!(cross_check_world(WorldPolarity::Positive, false, &pos).is_none());
        assert!(cross_check_world(WorldPolarity::Negative, false, &neg).is_none());
        let absence = oracle(VerdictStatus::Pass, Some(0));
        assert!(cross_check_world(WorldPolarity::Positive, true, &absence).is_none());
        // Unknown coverage (bare invariants) cannot contradict the guard-exercise claim
        let unknown = oracle(VerdictStatus::Pass, None);
        assert!(cross_check_world(WorldPolarity::Positive, false, &unknown).is_none());
    }

    #[test]
    fn cross_check_flags_every_kind_of_disagreement() {
        let r = cross_check_world(
            WorldPolarity::Positive,
            false,
            &oracle(VerdictStatus::Fail, Some(3)),
        )
        .expect("positive world failing in SQL");
        assert!(
            r.contains("satisfies the rule") && r.contains("FAIL"),
            "{r}"
        );

        let r = cross_check_world(
            WorldPolarity::Positive,
            false,
            &oracle(VerdictStatus::Pass, Some(0)),
        )
        .expect("positive world with unexercised guard");
        assert!(r.contains("exercises the rule's guard"), "{r}");

        let r = cross_check_world(
            WorldPolarity::Negative,
            false,
            &oracle(VerdictStatus::Pass, Some(3)),
        )
        .expect("negative world passing in SQL");
        assert!(r.contains("violates the rule") && r.contains("PASS"), "{r}");
    }

    #[test]
    fn world_key_ignores_fact_order() {
        let e = |id: &str| FactRecord::Entity {
            id: id.to_string(),
            fact_type: "M.T".to_string(),
            attrs: BTreeMap::new(),
            source_file: String::new(),
            line: 0,
        };
        assert_eq!(world_key(&[e("a"), e("b")]), world_key(&[e("b"), e("a")]));
        assert_ne!(world_key(&[e("a")]), world_key(&[e("a"), e("b")]));
    }
}
