//! Replay a protected suite once per affected package, retaining only the
//! differences needed to authorize each rule/backend partition.
use crate::{Options, Sides, impact::hash};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use siv_ir::verdict::VerdictStatus;
use siv_l2::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Replay {
    suites: BTreeMap<String, RulesetReplayComparison>,
    base_suites: BTreeMap<String, RulesetReplay>,
    fixtures: BTreeMap<String, Value>,
}
pub struct Outcome {
    pub needs_review: bool,
    pub detail: Value,
}

// Large attributes must not bury a change to temporal correspondence. Retain
// bounded pair metadata with the digests even when we elide the facts.
fn fixture_sample(change: &FactChange) -> Value {
    let full = json!(change);
    if full.to_string().len() <= 2048 {
        return full;
    }
    let mut sample = json!({
        "kind": change.kind,
        "identity":change.identity.chars().take(200).collect::<String>(),
        "before_digest":hash(&change.before),
        "after_digest":hash(&change.after),
    });
    for (key, fact) in [("before", &change.before), ("after", &change.after)] {
        if let Some(fact) = fact
            && let Some(snapshot) = fact.snapshot
        {
            sample[key] = json!({"snapshot":snapshot});
            if let Some(pair) = &fact.pair {
                sample[key]["pair"] = if pair.previous_id.len() <= 200 {
                    json!(pair)
                } else {
                    json!({"modified":pair.modified,"previous_id_digest":hash(&pair.previous_id)})
                };
            }
        }
    }
    sample
}

fn replay_package(
    sides: &Sides<'_>,
    alias: &str,
    project: &siv_pkg::LoadedProject,
    path: Option<&std::ffi::OsStr>,
) -> Result<RulesetReplay> {
    let scratch = crate::snapshot::Scratch::new()?;
    let env = siv_runner::formal::FormalEnvironment {
        verification_root: &project.root,
        system_root: &sides.candidate.root,
        scratch: Some(&scratch.0),
        path,
    };
    // L2 filters both declarative and external backends by their owning rule.
    Ok(replay_ruleset_scenarios_for_active_in(
        &sides.base.rulesets[alias].root,
        &project.rulesets[alias].root,
        Some(&active_rules(project)),
        None,
        Some(&env),
    )?)
}

impl Replay {
    fn reference(
        &mut self,
        sides: &Sides<'_>,
        alias: &str,
        opts: &Options,
    ) -> Result<&RulesetReplay> {
        if !self.base_suites.contains_key(alias) {
            let base = replay_package(sides, alias, sides.base, opts.reference_path.as_deref())?;
            self.base_suites.insert(alias.to_owned(), base);
        }
        Ok(&self.base_suites[alias])
    }

    pub fn inspect(
        &mut self,
        sides: &Sides<'_>,
        rule: &str,
        backend: &str,
        changes: &BTreeMap<String, Value>,
        opts: &Options,
    ) -> Result<Outcome> {
        let mut detail = json!({});
        let mut needs_review = false;
        let changed_rule = changes.keys().any(|k| {
            k == "rule"
                || k == "parameters"
                || k.starts_with("predicate:")
                || k.starts_with("type:")
                || k.starts_with("relation:")
                || k.starts_with("package:")
                || k.starts_with("backend:")
        });
        if changed_rule && let Some(alias) = sides.alias(rule) {
            if let (Some(_), Some(b)) = (
                sides.base.rulesets.get(alias),
                sides.candidate.rulesets.get(alias),
            ) {
                if !self.suites.contains_key(alias) {
                    let reference = self.reference(sides, alias, opts)?;
                    ensure!(
                        reference.compatibility == ReplayCompatibility::Compatible,
                        "protected suite is invalid for {alias}"
                    );
                    let proposed = replay_package(
                        sides,
                        alias,
                        sides.candidate,
                        opts.proposed_path.as_deref(),
                    )?;
                    let comparison = compare_ruleset_replays_with_active(
                        reference,
                        &proposed,
                        Some(&active_backend_pairs(sides.candidate, b)),
                    );
                    self.suites.insert(alias.to_owned(), comparison);
                }
                let comparison = &self.suites[alias];
                ensure!(
                    !comparison.inconclusive,
                    "incomplete scenario replay for {alias}"
                );
                let mut negative = false;
                let mut losses = BTreeMap::new();
                for d in comparison
                    .scenarios
                    .iter()
                    .filter(|d| d.rule == rule && d.backend == backend)
                {
                    negative |= d.original_failed;
                    if !d.lost_fingerprints.is_empty() || d.candidate_status.is_none() {
                        losses.insert(
                            format!("{}/{}", d.category, d.identity),
                            json!({
                                "count": d.lost_fingerprints.len(),
                                "digest": hash(&d.lost_fingerprints),
                                "sample": d.lost_fingerprints.iter().take(10).collect::<Vec<_>>(),
                                "removed": d.candidate_status.is_none(),
                            }),
                        );
                    }
                }
                needs_review |= !negative
                    || !losses.is_empty()
                    || comparison.compatibility == ReplayCompatibility::IncompatibleMetamodel;
                detail["scenarios"] = json!({"negative_evidence":negative,"losses":losses,"compatibility":comparison.compatibility});
            } else {
                needs_review = true;
                detail["scenarios"] = json!("missing original package");
            }
        }
        for name in changes.keys().filter_map(|k| k.strip_prefix("extractor:")) {
            if !self.fixtures.contains_key(name) {
                let result = if let (Some(a), Some(b)) = (
                    sides.base.extractors.get(name),
                    sides.candidate.extractors.get(name),
                ) {
                    let reference = replay_extractor_fixtures_in(
                        &a.root,
                        &a.root,
                        &sides.base.root,
                        opts.reference_path.as_deref(),
                    )?;
                    let proposed = replay_extractor_fixtures_in(
                        &a.root,
                        &b.root,
                        &sides.candidate.root,
                        opts.proposed_path.as_deref(),
                    )?;
                    let diff = compare_extractor_replays(&reference, &proposed);
                    let mut changes = BTreeMap::new();
                    for (fixture, records) in &diff.fixtures {
                        if !records.is_empty() {
                            let sample = records
                                .iter()
                                .take(10)
                                .map(fixture_sample)
                                .collect::<Vec<_>>();
                            changes.insert(fixture, json!({
                                "count": records.len(), "digest": hash(&records), "sample":sample
                            }));
                        }
                    }
                    if reference.fixtures.is_empty() {
                        json!({"missing_original_fixtures": true, "changes": changes})
                    } else {
                        json!(changes)
                    }
                } else {
                    json!({"changed":"extractor added or removed"})
                };
                self.fixtures.insert(name.to_owned(), result);
            }
            let changes = &self.fixtures[name];
            if changes.as_object().is_some_and(|o| !o.is_empty()) {
                needs_review = true;
                detail["extractors"][name] = changes.clone();
            }
        }
        Ok(Outcome {
            needs_review,
            detail,
        })
    }

    /// Return whether an edited or removed original L2 scenario failed for this rule/backend.
    /// Unknown attribution is deliberately broad because the changed test cannot establish which
    /// rule it protects. Reuse the cached base replay used by ordinary rule-impact checks.
    pub fn protected_scenario(
        &mut self,
        sides: &Sides<'_>,
        rule: &str,
        backend: &str,
        changes: &BTreeMap<String, Value>,
        opts: &Options,
    ) -> Result<bool> {
        let Some(alias) = sides.alias(rule) else {
            return Ok(true);
        };
        let Some(package) = sides.base.rulesets.get(alias) else {
            return Ok(true);
        };
        let changed = changes
            .keys()
            .filter_map(|key| {
                key.strip_prefix(&format!("scenario:{alias}:"))
                    .filter(|_| changes[key]["before"].is_string())
            })
            .collect::<Vec<_>>();
        if changed.is_empty() {
            return Ok(false);
        }
        let base = self.reference(sides, alias, opts)?;
        if base.compatibility != ReplayCompatibility::Compatible {
            return Ok(true);
        }
        for relative in changed {
            let path = package.root.join(relative);
            let Ok(file) = siv_pkg::loader::read_siv(&path) else {
                return Ok(true);
            };
            let scenarios = file
                .declarations
                .iter()
                .filter_map(|decl| match decl {
                    siv_ir::ast::Declaration::Scenario(scenario) => Some(scenario.name.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if scenarios.len() != 1 {
                return Ok(true);
            }
            let category = relative.split('/').nth(1).unwrap_or_default();
            let Some(original) = base.scenarios.iter().find(|scenario| {
                scenario.identity == scenarios[0] && scenario.category == category
            }) else {
                return Ok(true);
            };
            if !original
                .evidence
                .iter()
                .any(|e| e.actual == VerdictStatus::Fail)
            {
                return Ok(true);
            }
            let evidence = original
                .evidence
                .iter()
                .filter(|e| e.rule == rule && e.backend == backend)
                .collect::<Vec<_>>();
            if evidence.len() != 1
                || matches!(
                    evidence[0].actual,
                    VerdictStatus::Error | VerdictStatus::NoEvidence | VerdictStatus::Skipped
                )
            {
                return Ok(true);
            }
            if evidence[0].actual == VerdictStatus::Fail {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn active_rules(project: &siv_pkg::LoadedProject) -> std::collections::BTreeSet<String> {
    project
        .ruleset
        .iter()
        .flat_map(|ruleset| &ruleset.uses)
        .map(|usage| usage.rule.as_dotted())
        .collect()
}

fn active_backend_pairs(
    project: &siv_pkg::LoadedProject,
    package: &siv_pkg::LoadedRuleset,
) -> std::collections::BTreeSet<(String, String)> {
    let rules = active_rules(project);
    let mut active = package
        .backends
        .iter()
        .filter(|backend| rules.contains(&backend.manifest.rule))
        .map(|backend| (backend.manifest.rule.clone(), backend.manifest.id.clone()))
        .collect::<std::collections::BTreeSet<_>>();
    for declaration in package.files.iter().flat_map(|file| &file.declarations) {
        if let siv_ir::ast::Declaration::Rule(rule) = declaration {
            let name = rule.name.as_dotted();
            if rules.contains(&name) {
                active.insert((name, "declarative".to_owned()));
            }
        }
    }
    active
}
