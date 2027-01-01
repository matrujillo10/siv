//! Replays protected L2 inputs against a verifier revision for governance comparisons.

use crate::certifier::extractor::{FixtureInput, compare_extractor_output, fixture_dirs, paired};
use crate::certifier::{
    empty_binder, eval_single_rule_on_facts, run_custom_backend_on_facts,
    run_custom_backend_on_facts_in,
};
use crate::scenario::{expectations, matches_rules, scenario_files, scenario_world};
use crate::{L2Error, Result};
use serde::{Deserialize, Serialize};
use siv_ir::ast::{Declaration, ScenarioDecl, ScenarioExpect, SivFile};
use siv_ir::fact::FactRecord;
use siv_ir::manifest::{BackendExecution, ExtractorRuntimeConfig};
use siv_ir::verdict::{BackendVerdict, SubjectSnapshot, VerdictStatus};
use siv_lang::typecheck_files;
use siv_pkg::{LoadedRuleset, load_extractor_package, load_ruleset_package};
use siv_runner::{RuleSubject, fingerprint};
use siv_solver::merge_l0_package_with_params;
use siv_store::{
    FactStore,
    extractor::{EntityPair, TemporalScope},
    parse_jsonl,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayCompatibility {
    Compatible,
    IncompatibleMetamodel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioReplayEvidence {
    pub rule: String,
    pub backend: String,
    pub expected: Option<VerdictStatus>,
    pub actual: VerdictStatus,
    pub passed: Option<bool>,
    pub violation_fingerprints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioReplay {
    pub identity: String,
    pub category: String,
    pub expected: VerdictStatus,
    pub actual: VerdictStatus,
    pub passed: bool,
    pub evidence: Vec<ScenarioReplayEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesetReplay {
    pub compatibility: ReplayCompatibility,
    pub incompatibility_detail: Option<String>,
    pub scenarios: Vec<ScenarioReplay>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesetReplayComparison {
    pub compatibility: ReplayCompatibility,
    pub inconclusive: bool,
    pub scenarios: Vec<ScenarioReplayDelta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioReplayDelta {
    pub identity: String,
    pub category: String,
    pub rule: String,
    pub backend: String,
    pub original_status: Option<VerdictStatus>,
    pub candidate_status: Option<VerdictStatus>,
    pub original_failed: bool,
    pub lost_fingerprints: Vec<String>,
    pub gained_fingerprints: Vec<String>,
}

/// Loads the original scenarios, then evaluates those exact cases using the verifier at
/// `verifier_dir`. Scenario order and the verifier's own scenario files do not affect the replay.
pub fn replay_ruleset_scenarios(original_dir: &Path, verifier_dir: &Path) -> Result<RulesetReplay> {
    replay_ruleset_scenarios_for_active(original_dir, verifier_dir, None, None)
}

/// Replays only the rule/backend names active in the enclosing project when selectors are given.
/// `None` selects the whole package for standalone L2 certification.
pub fn replay_ruleset_scenarios_for_active(
    original_dir: &Path,
    verifier_dir: &Path,
    active_rules: Option<&BTreeSet<String>>,
    active_backends: Option<&BTreeSet<String>>,
) -> Result<RulesetReplay> {
    replay_ruleset_scenarios_for_active_in(
        original_dir,
        verifier_dir,
        active_rules,
        active_backends,
        None,
    )
}

/// Context-aware variant for the evaluator after its backend trust preflight. Formal subprocesses
/// receive the protected verifier root, shared candidate system root, scratch path and PATH.
pub fn replay_ruleset_scenarios_for_active_in(
    original_dir: &Path,
    verifier_dir: &Path,
    active_rules: Option<&BTreeSet<String>>,
    active_backends: Option<&BTreeSet<String>>,
    formal_environment: Option<&siv_runner::formal::FormalEnvironment<'_>>,
) -> Result<RulesetReplay> {
    let original = load_ruleset_package(original_dir)?;
    let verifier = load_ruleset_package(verifier_dir)?;
    let mut cases = original_scenarios(original_dir)?;
    // Check authored names before selection: a typo must not look like a deliberate removal.
    if cases
        .iter()
        .any(|(_, sc)| matches!(sc.expect, ScenarioExpect::Rules(_)))
    {
        let mut files = original.files;
        files.extend(replay_files(&cases));
        typecheck_files(&files)?;
    }
    replay_cases(
        &mut cases,
        &verifier,
        active_rules,
        active_backends,
        formal_environment,
    )
}

fn original_scenarios(root: &Path) -> Result<Vec<(String, ScenarioDecl)>> {
    let mut out = Vec::new();
    for (category, suite) in siv_pkg::loader::ScenarioSuite::load_original(root)? {
        let files = if category == "scenarios" {
            scenario_files(suite)?
        } else {
            suite
                .files
                .into_iter()
                .map(|entry| entry.parse())
                .collect::<std::result::Result<_, _>>()?
        };
        for file in files {
            for decl in file.declarations {
                if let Declaration::Scenario(sc) = decl {
                    out.push((category.into(), sc));
                }
            }
        }
    }
    Ok(out)
}

fn replay_files(cases: &[(String, ScenarioDecl)]) -> impl Iterator<Item = SivFile> {
    cases.iter().map(|(_, sc)| SivFile {
        path: "<l2-governance-replay>".to_string(),
        declarations: vec![Declaration::Scenario(sc.clone())],
    })
}

fn replay_cases(
    cases: &mut [(String, ScenarioDecl)],
    verifier: &LoadedRuleset,
    active_rules: Option<&BTreeSet<String>>,
    active_backends: Option<&BTreeSet<String>>,
    formal_environment: Option<&siv_runner::formal::FormalEnvironment<'_>>,
) -> Result<RulesetReplay> {
    if verifier.origin.is_external()
        && formal_environment.is_none()
        && let Some(backend) = verifier.backends.iter().find(|b| {
            active_backends.is_none_or(|active| active.contains(&b.manifest.id))
                && matches!(b.manifest.execution, BackendExecution::Formal { .. })
        })
    {
        return Err(L2Error::UntrustedExternalFormalBackend {
            backend: backend.manifest.id.clone(),
        });
    }
    let mut files = verifier.files.clone();
    // A removed rule changes which results are expected, not which facts are replayed.
    // Keep the original case even if every named expectation is inactive.
    let candidate = typecheck_files(&files)?;
    for (_, sc) in cases.iter_mut() {
        if let ScenarioExpect::Rules(items) = &mut sc.expect {
            items.retain(|(name, _)| {
                let name = name.as_dotted();
                candidate.rules.contains_key(&name)
                    && active_rules.is_none_or(|active| active.contains(&name))
            });
        }
    }
    // Only a valid candidate that cannot express the original facts is incompatible.
    files.extend(replay_files(cases));
    let env = match typecheck_files(&files) {
        Ok(env) => env,
        Err(e) => {
            return Ok(RulesetReplay {
                compatibility: ReplayCompatibility::IncompatibleMetamodel,
                incompatibility_detail: Some(e.to_string()),
                scenarios: Vec::new(),
            });
        }
    };
    let merged = merge_l0_package_with_params(&env, &verifier.files, &verifier.manifest.l2.params)?;
    let summaries = rule_summaries(&verifier.files);
    let opaque_metamodels = verifier
        .files
        .iter()
        .flat_map(|f| &f.declarations)
        .filter_map(|d| {
            if let Declaration::OpaqueRule(o) = d {
                Some((
                    o.name.as_dotted(),
                    o.metamodels
                        .iter()
                        .map(|m| m.as_dotted())
                        .collect::<Vec<_>>(),
                ))
            } else {
                None
            }
        })
        .collect::<BTreeMap<_, _>>();
    let mut scenarios = Vec::new();
    let needs_previous = merged.rules.iter().any(|r| {
        active_rules.is_none_or(|a| a.contains(&r.name))
            && env.rules.get(&r.name).is_some_and(|sig| sig.temporal)
    });
    for (category, sc) in cases.iter() {
        let (facts, previous) = match scenario_world(&env, sc, needs_previous) {
            Ok(f) => f,
            Err(e) => {
                return Ok(RulesetReplay {
                    compatibility: ReplayCompatibility::IncompatibleMetamodel,
                    incompatibility_detail: Some(e.to_string()),
                    scenarios: Vec::new(),
                });
            }
        };
        let (expected, authored) = expectations(sc, &env, active_rules);
        let mut evidence = Vec::new();
        for rule in &merged.rules {
            if active_rules.is_some_and(|active| !active.contains(&rule.name)) {
                continue;
            }
            let summary = summaries.get(&rule.name).map(String::as_str).unwrap_or("");
            let bv = eval_single_rule_on_facts(
                &env,
                &merged,
                rule,
                summary,
                &facts,
                &empty_binder(),
                previous.as_ref(),
            )?;
            let expected = authored.get(&rule.name).copied();
            evidence.push(make_evidence(&bv, expected));
        }
        for backend in &verifier.backends {
            if active_rules.is_some_and(|active| !active.contains(&backend.manifest.rule)) {
                continue;
            }
            if active_backends.is_some_and(|active| !active.contains(&backend.manifest.id)) {
                continue;
            }
            if matches!(backend.manifest.execution, BackendExecution::Declarative) {
                continue;
            }
            let Some(metamodels) = opaque_metamodels.get(&backend.manifest.rule) else {
                continue;
            };
            let subject = RuleSubject::Opaque {
                name: &backend.manifest.rule,
                metamodels,
            };
            let params = BTreeMap::new();
            let bv = if formal_environment.is_some() {
                run_custom_backend_on_facts_in(
                    &env,
                    backend,
                    subject,
                    &params,
                    &facts,
                    &empty_binder(),
                    formal_environment,
                )?
            } else {
                run_custom_backend_on_facts(&env, backend, subject, &params, &facts)?
            };
            let expected = authored.get(&backend.manifest.rule).copied();
            evidence.push(make_evidence(&bv, expected));
        }
        evidence.sort_by(|a, b| (&a.rule, &a.backend).cmp(&(&b.rule, &b.backend)));
        let actual = if evidence.iter().any(|e| e.actual == VerdictStatus::Error) {
            VerdictStatus::Error
        } else if evidence.iter().any(|e| e.actual == VerdictStatus::Fail) {
            VerdictStatus::Fail
        } else if evidence
            .iter()
            .any(|e| e.actual == VerdictStatus::NoEvidence)
            || evidence.is_empty()
        {
            VerdictStatus::NoEvidence
        } else {
            VerdictStatus::Pass
        };
        // Bare failures in protected legacy buckets only promised a package failure.
        // Attribute protection from observed fingerprints, never an invented rule assertion.
        let legacy_fail = category != "scenarios" && matches!(sc.expect, ScenarioExpect::Fail);
        let passed = actual == expected
            && (legacy_fail
                || matches_rules(
                    &authored,
                    evidence.iter().map(|e| (e.rule.as_str(), e.actual)),
                ));
        scenarios.push(ScenarioReplay {
            identity: sc.name.clone(),
            category: category.clone(),
            expected,
            actual,
            passed,
            evidence,
        });
    }
    scenarios.sort_by(|a, b| (&a.category, &a.identity).cmp(&(&b.category, &b.identity)));
    Ok(RulesetReplay {
        compatibility: ReplayCompatibility::Compatible,
        incompatibility_detail: None,
        scenarios,
    })
}

fn make_evidence(bv: &BackendVerdict, expected: Option<VerdictStatus>) -> ScenarioReplayEvidence {
    let violation_fingerprints = bv
        .findings
        .iter()
        .map(|f| {
            if f.fingerprint.is_empty() {
                fingerprint(&bv.rule, &siv_runner::baseline::violation_ids(f))
            } else {
                f.fingerprint.clone()
            }
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    ScenarioReplayEvidence {
        rule: bv.rule.clone(),
        backend: if bv.backend_id.starts_with("declarative:") {
            "declarative".to_string()
        } else {
            bv.backend_id.clone()
        },
        expected,
        actual: bv.status,
        passed: expected.map(|value| value == bv.status),
        violation_fingerprints,
    }
}

fn rule_summaries(files: &[siv_ir::ast::SivFile]) -> BTreeMap<String, String> {
    files
        .iter()
        .flat_map(|f| &f.declarations)
        .filter_map(|d| {
            if let Declaration::Rule(r) = d {
                Some((r.name.as_dotted(), r.summary.clone()))
            } else {
                None
            }
        })
        .collect()
}

/// Computes original-minus-candidate and candidate-minus-original finding identities per scenario,
/// rule and backend. A negative/mutants FAIL remains explicit even when some fingerprints vanish.
pub fn compare_ruleset_replays(
    original: &RulesetReplay,
    candidate: &RulesetReplay,
) -> RulesetReplayComparison {
    compare_ruleset_replays_with_active(original, candidate, None)
}

/// Compare replay evidence while treating absent candidate rule/backend partitions as deliberate
/// removals. Missing evidence for a still-active partition remains inconclusive.
pub fn compare_ruleset_replays_with_active(
    original: &RulesetReplay,
    candidate: &RulesetReplay,
    active_backends: Option<&BTreeSet<(String, String)>>,
) -> RulesetReplayComparison {
    if original.compatibility == ReplayCompatibility::IncompatibleMetamodel
        || candidate.compatibility == ReplayCompatibility::IncompatibleMetamodel
    {
        return RulesetReplayComparison {
            compatibility: if candidate.compatibility == ReplayCompatibility::IncompatibleMetamodel
            {
                candidate.compatibility
            } else {
                original.compatibility
            },
            inconclusive: false,
            scenarios: Vec::new(),
        };
    }
    let mut deltas = Vec::new();
    let mut inconclusive = false;
    for os in &original.scenarios {
        let cs = candidate
            .scenarios
            .iter()
            .find(|s| s.identity == os.identity && s.category == os.category);
        if os.actual == VerdictStatus::Error
            || os.actual == VerdictStatus::NoEvidence
            || os.actual == VerdictStatus::Skipped
        {
            inconclusive = true;
        }
        for oe in &os.evidence {
            let ce = cs.and_then(|s| {
                s.evidence
                    .iter()
                    .find(|e| e.rule == oe.rule && e.backend == oe.backend)
            });
            let missing_active = ce.is_none()
                && active_backends
                    .is_none_or(|active| active.contains(&(oe.rule.clone(), oe.backend.clone())));
            if missing_active
                || matches!(
                    oe.actual,
                    VerdictStatus::Error | VerdictStatus::NoEvidence | VerdictStatus::Skipped
                )
                || ce.is_some_and(|e| {
                    matches!(
                        e.actual,
                        VerdictStatus::Error | VerdictStatus::NoEvidence | VerdictStatus::Skipped
                    )
                })
            {
                inconclusive = true;
            }
            let old = oe
                .violation_fingerprints
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>();
            let new = ce
                .map(|e| e.violation_fingerprints.iter().cloned().collect())
                .unwrap_or_default();
            deltas.push(ScenarioReplayDelta {
                identity: os.identity.clone(),
                category: os.category.clone(),
                rule: oe.rule.clone(),
                backend: oe.backend.clone(),
                original_status: Some(oe.actual),
                candidate_status: ce.map(|e| e.actual),
                original_failed: oe.actual == VerdictStatus::Fail
                    && (matches!(os.category.as_str(), "negative" | "mutants")
                        || (os.category == "scenarios"
                            && oe.expected == Some(VerdictStatus::Fail))),
                lost_fingerprints: old.difference(&new).cloned().collect(),
                gained_fingerprints: new.difference(&old).cloned().collect(),
            });
        }
    }
    for cs in &candidate.scenarios {
        if cs.actual == VerdictStatus::Error {
            inconclusive = true;
        }
        if original
            .scenarios
            .iter()
            .any(|s| s.identity == cs.identity && s.category == cs.category)
        {
            continue;
        }
        for ce in &cs.evidence {
            deltas.push(ScenarioReplayDelta {
                identity: cs.identity.clone(),
                category: cs.category.clone(),
                rule: ce.rule.clone(),
                backend: ce.backend.clone(),
                original_status: None,
                candidate_status: Some(ce.actual),
                original_failed: false,
                lost_fingerprints: Vec::new(),
                gained_fingerprints: ce.violation_fingerprints.clone(),
            });
        }
    }
    deltas.sort_by(|a, b| {
        (&a.category, &a.identity, &a.rule, &a.backend).cmp(&(
            &b.category,
            &b.identity,
            &b.rule,
            &b.backend,
        ))
    });
    RulesetReplayComparison {
        compatibility: ReplayCompatibility::Compatible,
        inconclusive,
        scenarios: deltas,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactChange {
    pub kind: String,
    pub identity: String,
    pub before: Option<ExtractorFact>,
    pub after: Option<ExtractorFact>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractorFact {
    pub owner_scope: String,
    /// Absent for ordinary fixtures. IDs are local to one snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SubjectSnapshot>,
    /// Only a current entity can carry correspondence metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair: Option<EntityPair>,
    pub fact: FactRecord,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractorFixtureReplay {
    pub fixtures: BTreeMap<String, Vec<ExtractorFact>>,
    /// Fixture-level expected-output checks, kept separate from cross-revision deltas.
    pub expected_matches: BTreeMap<String, bool>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractorFixtureComparison {
    pub fixtures: BTreeMap<String, Vec<FactChange>>,
}

/// Replays fixture inputs/options from `original_dir` using the extractor implementation at
/// `verifier_dir`. Emission order and source-location-only changes are ignored in comparison.
pub fn replay_extractor_fixtures(
    original_dir: &Path,
    verifier_dir: &Path,
    path: Option<&std::ffi::OsStr>,
) -> Result<ExtractorFixtureReplay> {
    replay_extractor_fixtures_in(original_dir, verifier_dir, verifier_dir, path)
}

/// Governance runs the verifier from its own project root. Resolve relative
/// programs and PATH entries exactly as in impact analysis and project runs.
pub fn replay_extractor_fixtures_in(
    original_dir: &Path,
    verifier_dir: &Path,
    verifier_root: &Path,
    path: Option<&std::ffi::OsStr>,
) -> Result<ExtractorFixtureReplay> {
    let original = load_extractor_package(original_dir)?;
    let verifier = load_extractor_package(verifier_dir)?;
    if original.manifest.extractor.temporal != verifier.manifest.extractor.temporal {
        return Err(L2Error::IncompatibleFixtureMode);
    }
    let schema = siv_store::ExtractorSchema::new(verifier.schema.clone());
    let mut fixtures = BTreeMap::new();
    let mut expected_matches = BTreeMap::new();
    for dir in fixture_dirs(original_dir)? {
        if !dir.join("expected.facts.jsonl").is_file() {
            continue;
        }
        let name = dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let expected_text =
            fs::read_to_string(dir.join("expected.facts.jsonl")).map_err(|source| L2Error::Io {
                path: dir.join("expected.facts.jsonl"),
                source,
            })?;
        if verifier.manifest.extractor.temporal {
            let (input, expected) = paired::load(&dir, &expected_text)?;
            let (_, actual) = paired::run(&verifier, &schema, &input, Some((verifier_root, path)))?;
            let actual = actual?;
            let report = paired::compare(&schema, &name, &expected, &actual)?;
            expected_matches.insert(name.clone(), report.passed);
            fixtures.insert(name, paired_records(actual));
            continue;
        }
        let input = FixtureInput::load(&dir)?;
        let (expected, _) = parse_jsonl(Cursor::new(expected_text))?;
        let rt = ExtractorRuntimeConfig {
            targets: vec![siv_ir::manifest::ExtractorTarget::optional(".")],
            trusted: true,
            options: input.options,
            ..Default::default()
        };
        let mut store = FactStore::open_in_memory()?;
        let prepared = siv_store::prepare_cli_extractor_for_verifier(
            &verifier.root,
            &verifier.manifest,
            &rt,
            &input.dir,
            true,
            verifier_root,
            path,
        )?;
        let stats = siv_store::extractor::execute_fixture_extractor(prepared, &mut store, true)?;
        let entities = store.load_all_entities()?;
        let relations = store.load_all_relations()?;
        let (matches, _) = compare_extractor_output(&schema, &expected, &entities, &relations);
        expected_matches.insert(
            name.clone(),
            matches && stats.fixture_duplicate_id.is_none(),
        );
        let mut records = entities
            .into_iter()
            .map(|e| ExtractorFact {
                owner_scope: e.scope_key,
                snapshot: None,
                pair: None,
                fact: FactRecord::Entity {
                    id: e.id,
                    fact_type: e.fact_type,
                    attrs: e.attrs,
                    source_file: e.source_file,
                    line: e.line,
                },
            })
            .collect::<Vec<_>>();
        records.extend(relations.into_iter().map(|r| ExtractorFact {
            owner_scope: r.scope_key,
            snapshot: None,
            pair: None,
            fact: FactRecord::Relation {
                name: r.name,
                from: r.from_id,
                to: r.to_ids,
                source_file: r.source_file,
                line: r.line,
            },
        }));
        records.sort_by_key(extractor_fact_key);
        fixtures.insert(name, records);
    }
    Ok(ExtractorFixtureReplay {
        fixtures,
        expected_matches,
    })
}

fn paired_records(mut scope: TemporalScope) -> Vec<ExtractorFact> {
    let mut records = Vec::with_capacity(scope.previous.len() + scope.current.len());
    for (snapshot, facts) in [
        (SubjectSnapshot::Previous, scope.previous),
        (SubjectSnapshot::Current, scope.current),
    ] {
        for fact in facts {
            let pair = match (snapshot, &fact) {
                (SubjectSnapshot::Current, FactRecord::Entity { id, .. }) => scope.pairs.remove(id),
                _ => None,
            };
            records.push(ExtractorFact {
                owner_scope: scope.scope_key.clone(),
                snapshot: Some(snapshot),
                pair,
                fact,
            });
        }
    }
    records.sort_by_key(extractor_fact_key);
    records
}

fn clear_fact_location(mut r: FactRecord) -> FactRecord {
    match &mut r {
        FactRecord::Entity {
            source_file, line, ..
        }
        | FactRecord::Relation {
            source_file, line, ..
        } => {
            source_file.clear();
            *line = 0;
        }
        FactRecord::Header { .. } => {}
    }
    r
}

fn fact_key(r: &FactRecord) -> String {
    match r {
        FactRecord::Header { schema_version } => format!("0:{schema_version}"),
        FactRecord::Entity {
            id,
            fact_type,
            attrs,
            ..
        } => format!(
            "1:{id}:{fact_type}:{}",
            serde_json::to_string(attrs).unwrap_or_default()
        ),
        FactRecord::Relation { name, from, to, .. } => format!("2:{from}:{name}:{}", to.join("\0")),
    }
}
fn extractor_fact_key(record: &ExtractorFact) -> (String, String) {
    (record.owner_scope.clone(), fact_key(&record.fact))
}
// File names and entity IDs commonly contain ':'. Frame the components so an
// owner/ID pair cannot accidentally replace a different pair during collection.
fn extractor_fact_identity(record: &ExtractorFact) -> String {
    let owner = &record.owner_scope;
    let identity = match &record.fact {
        FactRecord::Header { schema_version } => {
            serde_json::json!([owner, "header", schema_version])
        }
        FactRecord::Entity { id, .. } => serde_json::json!([owner, "entity", id]),
        FactRecord::Relation { name, from, to, .. } => {
            serde_json::json!([owner, "relation", name, from, to])
        }
    };
    match record.snapshot {
        Some(snapshot) => serde_json::json!([snapshot, identity]).to_string(),
        None => identity.to_string(),
    }
}
pub fn compare_extractor_replays(
    original: &ExtractorFixtureReplay,
    candidate: &ExtractorFixtureReplay,
) -> ExtractorFixtureComparison {
    let names = original
        .fixtures
        .keys()
        .chain(candidate.fixtures.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut fixtures = BTreeMap::new();
    for name in names {
        let index = |replay: &ExtractorFixtureReplay| {
            replay
                .fixtures
                .get(&name)
                .into_iter()
                .flatten()
                .cloned()
                .map(|mut r| {
                    r.fact = clear_fact_location(r.fact);
                    (extractor_fact_identity(&r), r)
                })
                .collect::<BTreeMap<_, _>>()
        };
        let mut a = index(original);
        let mut b = index(candidate);
        let keys = a.keys().chain(b.keys()).cloned().collect::<BTreeSet<_>>();
        let mut changes = Vec::new();
        for key in keys {
            let before = a.remove(&key);
            let after = b.remove(&key);
            if before != after {
                changes.push(FactChange {
                    kind: if before.is_some() && after.is_some() {
                        "modified"
                    } else if before.is_some() {
                        "removed"
                    } else {
                        "added"
                    }
                    .into(),
                    identity: key,
                    before,
                    after,
                });
            }
        }
        fixtures.insert(name, changes);
    }
    ExtractorFixtureComparison { fixtures }
}

#[cfg(test)]
mod governance_tests {
    use super::*;
    use siv_ir::fact::FactRecord;
    use std::collections::BTreeMap;

    #[test]
    fn rule_replay_comparison_reports_individual_fingerprint_losses_and_original_failures() {
        let original = RulesetReplay {
            compatibility: ReplayCompatibility::Compatible,
            incompatibility_detail: None,
            scenarios: vec![ScenarioReplay {
                identity: "legacy-negative".into(),
                category: "negative".into(),
                expected: VerdictStatus::Fail,
                actual: VerdictStatus::Fail,
                passed: true,
                evidence: vec![ScenarioReplayEvidence {
                    rule: "r.check".into(),
                    backend: "b1".into(),
                    expected: Some(VerdictStatus::Fail),
                    actual: VerdictStatus::Fail,
                    passed: Some(true),
                    violation_fingerprints: vec!["a".into(), "b".into()],
                }],
            }],
        };
        let candidate = RulesetReplay {
            compatibility: ReplayCompatibility::Compatible,
            incompatibility_detail: None,
            scenarios: vec![ScenarioReplay {
                identity: "legacy-negative".into(),
                category: "negative".into(),
                expected: VerdictStatus::Fail,
                actual: VerdictStatus::Fail,
                passed: true,
                evidence: vec![ScenarioReplayEvidence {
                    rule: "r.check".into(),
                    backend: "b1".into(),
                    expected: Some(VerdictStatus::Fail),
                    actual: VerdictStatus::Fail,
                    passed: Some(true),
                    violation_fingerprints: vec!["b".into(), "c".into()],
                }],
            }],
        };
        let delta = &compare_ruleset_replays(&original, &candidate).scenarios[0];
        assert!(delta.original_failed);
        assert_eq!(delta.lost_fingerprints, vec!["a"]);
        assert_eq!(delta.gained_fingerprints, vec!["c"]);
    }

    #[test]
    fn removed_rule_or_backend_is_a_loss_while_missing_active_evidence_is_inconclusive() {
        let original = RulesetReplay {
            compatibility: ReplayCompatibility::Compatible,
            incompatibility_detail: None,
            scenarios: vec![ScenarioReplay {
                identity: "bad".into(),
                category: "negative".into(),
                expected: VerdictStatus::Fail,
                actual: VerdictStatus::Fail,
                passed: true,
                evidence: vec![ScenarioReplayEvidence {
                    rule: "app.check".into(),
                    backend: "native".into(),
                    expected: Some(VerdictStatus::Fail),
                    actual: VerdictStatus::Fail,
                    passed: Some(true),
                    violation_fingerprints: vec!["fp1".into(), "fp2".into()],
                }],
            }],
        };
        let candidate = RulesetReplay {
            compatibility: ReplayCompatibility::Compatible,
            incompatibility_detail: None,
            scenarios: vec![ScenarioReplay {
                identity: "bad".into(),
                category: "negative".into(),
                expected: VerdictStatus::Fail,
                actual: VerdictStatus::NoEvidence,
                passed: false,
                evidence: vec![],
            }],
        };
        let removed_backend =
            compare_ruleset_replays_with_active(&original, &candidate, Some(&BTreeSet::new()));
        assert!(!removed_backend.inconclusive);
        assert_eq!(
            removed_backend.scenarios[0].lost_fingerprints,
            ["fp1", "fp2"]
        );
        assert_eq!(removed_backend.scenarios[0].candidate_status, None);

        let active_backend = BTreeSet::from([("app.check".to_owned(), "native".to_owned())]);
        let missing_active =
            compare_ruleset_replays_with_active(&original, &candidate, Some(&active_backend));
        assert!(missing_active.inconclusive);

        let removed_rule = compare_ruleset_replays_with_active(
            &original,
            &candidate,
            Some(&BTreeSet::from([(
                "app.other".to_owned(),
                "native".to_owned(),
            )])),
        );
        assert!(!removed_rule.inconclusive);
        assert_eq!(removed_rule.scenarios[0].lost_fingerprints, ["fp1", "fp2"]);
    }

    #[test]
    fn active_backend_error_stays_inconclusive() {
        let original = RulesetReplay {
            compatibility: ReplayCompatibility::Compatible,
            incompatibility_detail: None,
            scenarios: vec![ScenarioReplay {
                identity: "bad".into(),
                category: "negative".into(),
                expected: VerdictStatus::Fail,
                actual: VerdictStatus::Fail,
                passed: true,
                evidence: vec![ScenarioReplayEvidence {
                    rule: "app.check".into(),
                    backend: "native".into(),
                    expected: Some(VerdictStatus::Fail),
                    actual: VerdictStatus::Fail,
                    passed: Some(true),
                    violation_fingerprints: vec!["fp1".into()],
                }],
            }],
        };
        let candidate = RulesetReplay {
            compatibility: ReplayCompatibility::Compatible,
            incompatibility_detail: None,
            scenarios: vec![ScenarioReplay {
                identity: "bad".into(),
                category: "negative".into(),
                expected: VerdictStatus::Fail,
                actual: VerdictStatus::Error,
                passed: false,
                evidence: vec![ScenarioReplayEvidence {
                    rule: "app.check".into(),
                    backend: "native".into(),
                    expected: Some(VerdictStatus::Fail),
                    actual: VerdictStatus::Error,
                    passed: Some(false),
                    violation_fingerprints: vec![],
                }],
            }],
        };
        let backends = BTreeSet::from([("app.check".to_owned(), "native".to_owned())]);
        assert!(
            compare_ruleset_replays_with_active(&original, &candidate, Some(&backends),)
                .inconclusive
        );
    }

    #[test]
    fn extractor_comparison_ignores_location_and_emission_order_but_keeps_content() {
        let entity = |id: &str, line| ExtractorFact {
            owner_scope: "same-scope".into(),
            snapshot: None,
            pair: None,
            fact: FactRecord::Entity {
                id: id.into(),
                fact_type: "m.T".into(),
                attrs: BTreeMap::from([("x".into(), serde_json::json!(1))]),
                source_file: format!("x{line}"),
                line,
            },
        };
        let old = ExtractorFixtureReplay {
            fixtures: BTreeMap::from([("small".into(), vec![entity("one", 1), entity("two", 2)])]),
            expected_matches: BTreeMap::new(),
        };
        let new = ExtractorFixtureReplay {
            fixtures: BTreeMap::from([(
                "small".into(),
                vec![entity("two", 900), entity("one", 99)],
            )]),
            expected_matches: BTreeMap::new(),
        };
        assert!(compare_extractor_replays(&old, &new).fixtures["small"].is_empty());
        let changed = ExtractorFixtureReplay {
            fixtures: BTreeMap::from([(
                "small".into(),
                vec![ExtractorFact {
                    owner_scope: "same-scope".into(),
                    snapshot: None,
                    pair: None,
                    fact: FactRecord::Entity {
                        id: "one".into(),
                        fact_type: "m.Other".into(),
                        attrs: BTreeMap::new(),
                        source_file: "whatever".into(),
                        line: 0,
                    },
                }],
            )]),
            expected_matches: BTreeMap::new(),
        };
        let changes = &compare_extractor_replays(&old, &changed).fixtures["small"];
        assert_eq!(changes.len(), 2);
        assert!(
            changes
                .iter()
                .any(|c| c.kind == "modified" && c.identity == r#"["same-scope","entity","one"]"#)
        );
    }

    #[test]
    fn built_in_declarative_backend_has_runner_partition_identity() {
        let bv = BackendVerdict {
            backend_id: "declarative:r.check".into(),
            rule: "r.check".into(),
            regime: siv_ir::verdict::Regime::ExactStatic,
            l2_tier: siv_ir::verdict::L2Tier::DeclarativeExact,
            status: VerdictStatus::Pass,
            blocking_no_evidence: false,
            findings: Vec::new(),
            error: None,
            blind_spots: Vec::new(),
            entities_evaluated: Some(0),
            coverage_kind: siv_ir::verdict::CoverageKind::Entities,
        };
        let replay = make_evidence(&bv, Some(VerdictStatus::Pass));
        assert_eq!(replay.backend, "declarative");
        assert_eq!(replay.rule, "r.check");
    }
}
