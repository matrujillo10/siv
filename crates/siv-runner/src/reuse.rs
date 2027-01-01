//! Reuse only the unfiltered evidence. Target selection, trust checks,
//! extraction, proof of consistency, policy application and the report are
//! evaluated for the current invocation. The local store is trusted like
//! the fact cache. Checksums detect damage, they do not authenticate it.
mod opaque;
pub(crate) use opaque::OpaqueKey;

use crate::aggregator::InvariantMeta;
use crate::certification::{FormalRuleSemantics, metamodel_schema_digest};
use crate::declarative::{DeclarativeEvaluation, Witnesses, witness_formula, witness_order};
use crate::projector::ProjectionResult;
use crate::{InputScope, attribution::Group};
use serde::{Deserialize, Serialize};
use siv_ir::verdict::{BackendVerdict, L2Tier, Regime, VerdictStatus};
use siv_lang::TypeEnv;
use siv_pkg::LoadedProject;
use siv_solver::{MergedModel, MergedRule};
use siv_store::{FactStore, sha256_hex};
use std::collections::{BTreeMap, BTreeSet};

// Bump on changes to schema validation, projection, SQL or evidence semantics.
const FORMAT: &str = "raw-verification-v5";

#[derive(Serialize, Deserialize)]
struct SavedRule {
    key: String,
    evidence: DeclarativeEvaluation,
}

impl SavedRule {
    fn can_explain(
        &self,
        rule: &MergedRule,
        exceptions: &crate::tolerances::Exceptions,
        baselines: &crate::baseline::BaselineState,
    ) -> bool {
        match &self.evidence.witnesses {
            Witnesses::Complete => true,
            Witnesses::Partial(order) => {
                *order == witness_order(rule, &self.evidence, exceptions, baselines)
            }
            Witnesses::Missing => {
                self.evidence.raw.findings.is_empty() || witness_formula(rule).is_none()
            }
        }
    }

    fn valid(&self, rule: &MergedRule, key: &str) -> bool {
        let result = &self.evidence;
        let raw = &result.raw;
        self.key == key
            && raw.rule == rule.name
            && raw.backend_id == format!("declarative:{}", rule.name)
            && raw.regime == Regime::ExactStatic
            && raw.l2_tier == L2Tier::DeclarativeExact
            && raw.has_conclusive_findings()
            && raw.error.is_none()
            && (raw.status == VerdictStatus::Pass) == raw.findings.is_empty()
            && raw.findings.len() == result.matched.len()
            && raw
                .findings
                .iter()
                .all(|f| f.rule == rule.name && f.tuple.len() == rule.for_vars.len())
            && result
                .matched
                .iter()
                .flatten()
                .all(|idx| rule.exception_indices.contains(idx))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Record {
    projection_key: String,
    projection: Option<ProjectionResult>,
    rules: BTreeMap<String, SavedRule>,
    #[serde(default)]
    opaque: BTreeMap<String, BackendVerdict>,
}

/// A single bounded generation in the automatically rebuildable store. No
/// database handle or transaction survives across the evaluation.
pub(crate) struct Reuse {
    explain: bool,
    record: Record,
    keys: BTreeMap<String, String>,
    versions: Vec<i64>,
    changed: bool,
    active_opaque: BTreeSet<String>,
}

fn schema(env: &TypeEnv) -> String {
    metamodel_schema_digest(env, &env.metamodels.keys().cloned().collect::<Vec<_>>())
}

fn digest(value: &impl Serialize) -> Option<String> {
    serde_json::to_vec(value)
        .ok()
        .map(|bytes| sha256_hex(&bytes))
}

/// A concurrent writer must not cause a result computed on newer facts
/// to be published under an older key. Include the attached manual store.
fn versions(store: &FactStore) -> Option<Vec<i64>> {
    let conn = store.connection();
    let mut result = vec![
        conn.query_row("PRAGMA main.data_version", [], |r| r.get(0))
            .ok()?,
    ];
    let manual: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name='inputs')",
            [],
            |r| r.get(0),
        )
        .ok()?;
    if manual {
        result.push(
            conn.query_row("PRAGMA inputs.data_version", [], |r| r.get(0))
                .ok()?,
        );
    }
    Some(result)
}

fn read(store: &FactStore) -> Option<Record> {
    let (digest, bytes): (String, Vec<u8>) = store
        .connection()
        .query_row(
            "SELECT digest, payload FROM main.verification WHERE slot=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    if sha256_hex(&bytes) != digest {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn without_witnesses(evidence: &mut DeclarativeEvaluation) {
    for finding in &mut evidence.raw.findings {
        finding.evidence.quantifiers.clear();
        finding.evidence.incomplete = None;
    }
}

impl Reuse {
    pub fn prepare(
        store: &FactStore,
        project: &LoadedProject,
        model: &MergedModel,
        meta: &BTreeMap<String, InvariantMeta>,
        explain: Option<(
            &crate::tolerances::Exceptions,
            &crate::baseline::BaselineState,
        )>,
    ) -> Option<Self> {
        if model.rules.is_empty()
            && !project
                .rulesets
                .values()
                .flat_map(|rs| &rs.backends)
                .any(|b| b.manifest.cacheable && model.opaque_rules.contains(&b.manifest.rule))
        {
            return None;
        }
        let before = versions(store)?;
        let facts = store.fact_digests().ok()?;
        let automatic: Vec<_> = project
            .extractors
            .iter()
            .filter(|(alias, _)| project.runtime.extractors.contains_key(*alias))
            .map(|(alias, p)| (alias, &p.manifest.package.name, schema(&p.schema)))
            .collect();
        let manual: Vec<_> = project
            .ingest_schemas
            .iter()
            .map(|(id, env)| (id, schema(env)))
            .collect();
        let model_key = digest(&(
            FORMAT,
            env!("CARGO_PKG_VERSION"),
            &facts.manual,
            automatic,
            manual,
            schema(&project.type_env),
            &project.resolved_binder,
            &project.binding_sources,
            &model.bound_classes,
            &model.bound_relations,
        ))?;
        let projection_key = digest(&(&model_key, &facts))?;
        let groups = Group::collect(project, model, &facts);
        let mut keys = BTreeMap::new();
        for rule in &model.rules {
            // Typed exceptions participate in the SQL coverage and match
            // columns. Fingerprint exceptions and baselines are applied later.
            let guards: Vec<_> = rule
                .exception_indices
                .iter()
                .map(|idx| {
                    let e = &model.exceptions[*idx];
                    (
                        idx,
                        &e.id,
                        &e.rule_name,
                        &e.bound_class_id,
                        &e.target_var,
                        &e.when_guard,
                    )
                })
                .collect();
            // Keep a global receipt for schema and graph validity. After any
            // fact change, projection must succeed before a single rule hit.
            // A typed exception can read beyond the rule's own input scope.
            let inputs = match &groups {
                Some(groups) if guards.is_empty() => {
                    let scope = InputScope::for_rule(rule, &model.env);
                    let selected: Vec<_> = groups.iter().filter(|g| g.touches(&scope)).collect();
                    digest(&(&model_key, selected))?
                }
                _ => projection_key.clone(),
            };
            // A permission alone is applied after evaluation. Its optional
            // measurement changes the raw SQL columns even if the violation
            // predicate and the tuple fingerprint are unchanged.
            let limit = model.env.rules.get(&rule.name)?.baseline_limit.as_ref();
            let key = digest(&(
                inputs,
                limit,
                &rule.name,
                &rule.params,
                FormalRuleSemantics::from(rule),
                &meta.get(&rule.name)?.summary,
                guards,
            ))?;
            keys.insert(rule.name.clone(), key);
        }
        let mut record = read(store).unwrap_or_default();
        if versions(store)? != before {
            return None;
        }
        let changed = record.projection_key != projection_key || record.rules.len() != keys.len();
        if record.projection_key != projection_key {
            record.projection = None;
            record.opaque.clear();
            record.projection_key = projection_key;
        }
        record.rules.retain(|name, _| keys.contains_key(name));
        for rule in &model.rules {
            if let Some(saved) = record.rules.get(&rule.name)
                && (!saved.valid(rule, &keys[&rule.name])
                    || explain.is_some_and(|(exceptions, baselines)| {
                        !saved.can_explain(rule, exceptions, baselines)
                    }))
            {
                record.rules.remove(&rule.name);
            }
        }
        Some(Self {
            explain: explain.is_some(),
            record,
            keys,
            versions: before,
            active_opaque: BTreeSet::new(),
            changed,
        })
    }

    pub fn projection(&self) -> Option<ProjectionResult> {
        if self.keys.len() == self.record.rules.len() {
            self.record.projection.clone()
        } else {
            None
        }
    }

    pub fn projected(&mut self, projection: &ProjectionResult) {
        if projection.data_quality_errors.is_empty() {
            if self.record.projection.is_none() {
                self.record.projection = Some(projection.clone());
                self.changed = true;
            }
        } else {
            self.record = Record::default();
        }
    }

    pub fn get(&self, name: &str) -> Option<DeclarativeEvaluation> {
        let mut result = self.record.rules.get(name)?.evidence.clone();
        if !self.explain {
            without_witnesses(&mut result);
        }
        Some(result)
    }

    pub fn observe(&mut self, rule: &MergedRule, evaluation: &DeclarativeEvaluation) {
        if self.record.projection.is_none() {
            return;
        }
        let key = self.keys[&rule.name].clone();
        let mut evidence = evaluation.clone();
        if matches!(evidence.witnesses, Witnesses::Missing) {
            without_witnesses(&mut evidence);
        }
        let saved = SavedRule { key, evidence };
        if saved.valid(rule, &self.keys[&rule.name]) {
            self.record.rules.insert(rule.name.clone(), saved);
            self.changed = true;
        }
    }

    pub fn save(mut self, store: &FactStore) {
        self.changed |= self.record.opaque.len() != self.active_opaque.len();
        self.record
            .opaque
            .retain(|k, _| self.active_opaque.contains(k));
        if !self.changed
            || self.record.projection.is_none()
            || versions(store).as_ref() != Some(&self.versions)
        {
            return;
        }
        let Ok(bytes) = serde_json::to_vec(&self.record) else {
            return;
        };
        if let Err(e) = store.connection().execute(
            "INSERT OR REPLACE INTO main.verification(slot,digest,payload) VALUES (1,?1,?2)",
            rusqlite::params![sha256_hex(&bytes), bytes],
        ) {
            eprintln!("warning: could not cache verification evidence: {e}");
        }
    }
}
