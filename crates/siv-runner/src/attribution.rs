//! Validate the inputs of active rules and attribute extractor blind spots.
//!
//! Both decisions use the same supply paths, even if this run emitted no facts.
//! The static check is precise to the entity types and relations read by a rule.
//! Reports conservatively attribute all extractors feeding its metamodels.

use crate::InputScope;
use crate::error::Result;
use siv_ir::ast::QualIdent;
use siv_lang::TypeEnv;
use siv_pkg::{BoundSource, LoadedProject};
use siv_solver::MergedModel;
use siv_store::FactStore;
use std::collections::{BTreeMap, BTreeSet};

/// Entities and relations stored per extractor id (`package.name`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractorFacts {
    /// `extractor_id -> distinct fact types`.
    pub types: BTreeMap<String, BTreeSet<String>>,
    /// `extractor_id -> distinct raw relation names`.
    pub relations: BTreeMap<String, BTreeSet<String>>,
    pub entity_counts: BTreeMap<String, usize>,
    pub relation_counts: BTreeMap<String, usize>,
}

/// Reads what every extractor wrote to the Fact Store (cached facts included: they are the
/// facts this run evaluates).
pub fn extractor_facts(store: &FactStore) -> Result<ExtractorFacts> {
    let conn = store.connection();
    let mut out = ExtractorFacts::default();
    let mut stmt = conn.prepare(
        "SELECT extractor_id, fact_type, COUNT(*) FROM raw_entities GROUP BY extractor_id, fact_type",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (ext, ty, n) = row?;
        *out.entity_counts.entry(ext.clone()).or_default() += n.max(0) as usize;
        out.types.entry(ext).or_default().insert(ty);
    }
    let mut stmt = conn.prepare(
        "SELECT extractor_id, name, COUNT(*) FROM raw_relations GROUP BY extractor_id, name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (ext, name, n) = row?;
        *out.relation_counts.entry(ext.clone()).or_default() += n.max(0) as usize;
        out.relations.entry(ext).or_default().insert(name);
    }
    Ok(out)
}

fn qual(name: &str) -> QualIdent {
    QualIdent::new(
        name.split('.').map(String::from).collect(),
        siv_ir::Span::default(),
    )
}

/// A relation supplies edges only. It cannot establish either endpoint's
/// membership. Only entity declarations and entity bindings do that.
#[derive(Default)]
struct Supply {
    types: BTreeSet<String>,
    relations: BTreeSet<String>,
}

impl Supply {
    fn add_type(&mut self, env: &TypeEnv, name: &str) {
        let mut next = Some(name);
        while let Some(ty) = next {
            if !self.types.insert(ty.to_owned()) {
                break;
            }
            next = env.subset_parent.get(ty).map(String::as_str);
        }
    }

    fn producer(
        project: &LoadedProject,
        model: &MergedModel,
        schema: &TypeEnv,
        alias: &str,
        manual: bool,
    ) -> Self {
        let env = &model.env;
        let mut out = Self::default();
        let owned = |src: &BoundSource| src.alias == alias && src.manual == manual;
        for ty in schema.entity_fields.keys() {
            if env.entity_fields.contains_key(ty) {
                out.add_type(env, ty);
            }
        }
        for class in &model.bound_classes {
            if project
                .binding_sources
                .entities
                .get(&class.source_type)
                .is_some_and(owned)
            {
                for ty in &class.targets {
                    out.add_type(env, ty);
                }
            }
        }

        for rel in schema.metamodels.values().flat_map(|mm| &mm.relations) {
            if env.resolve_relation_by_qual(&qual(&rel.canonical)).is_ok() {
                out.relations.insert(rel.canonical.clone());
            }
        }
        for binding in &project.resolved_binder.relation_bindings {
            if project
                .binding_sources
                .relations
                .get(&binding.source_relation)
                .is_some_and(owned)
            {
                for target in &binding.targets {
                    // Targets were checked when loading the binder.
                    if let Ok(info) = env.resolve_relation_by_qual(&qual(target)) {
                        out.relations.insert(info.canonical);
                    }
                }
            }
        }

        // Start only from actual producer declarations. Cyclic implications
        // without an incoming edge cannot supply each other.
        loop {
            let before = out.relations.len();
            for edge in &model.bound_relations {
                if out.relations.contains(&edge.source_canonical) {
                    out.relations.insert(edge.target_canonical.clone());
                }
            }
            if before == out.relations.len() {
                break;
            }
        }
        out
    }
}

fn automatic<'a>(
    project: &'a LoadedProject,
    model: &'a MergedModel,
) -> impl Iterator<Item = (&'a str, Supply)> {
    project
        .extractors
        .iter()
        .filter(|(alias, _)| project.runtime.extractors.contains_key(*alias))
        .map(|(alias, package)| {
            (
                package.manifest.package.name.as_str(),
                Supply::producer(project, model, &package.schema, alias, false),
            )
        })
}

/// Fail before evaluation if any active declarative rule has no way to
/// receive one of its inputs. A valid filter may select zero facts. Opaque
/// rules expose an upper bound on access, not a list of required inputs.
pub fn check_supply(
    project: &LoadedProject,
    model: &MergedModel,
) -> std::result::Result<(), String> {
    let mut available = Supply::default();
    let mut temporal = BTreeSet::new();
    let mut ordinary = BTreeSet::new();
    let manual = project
        .ingest_schemas
        .iter()
        .map(|(alias, schema)| (false, Supply::producer(project, model, schema, alias, true)));
    let active = project
        .extractors
        .iter()
        .filter(|(alias, _)| project.runtime.extractors.contains_key(*alias))
        .map(|(alias, pkg)| {
            (
                pkg.manifest.extractor.temporal,
                Supply::producer(project, model, &pkg.schema, alias, false),
            )
        });
    let needs_pairs = model.has_temporal_rules();
    for (paired, source) in active.chain(manual) {
        if needs_pairs {
            let kinds = if paired { &mut temporal } else { &mut ordinary };
            kinds.extend(source.types.iter().cloned());
        }
        available.types.extend(source.types);
        available.relations.extend(source.relations);
    }

    let mut missing = BTreeSet::new();
    for rule in &model.rules {
        let scope = InputScope::for_rule(rule, &model.env);
        for ty in scope.types() {
            let base = siv_ir::ir::previous_base(ty).unwrap_or(ty);
            if !available.types.contains(base) {
                missing.insert(format!("rule '{}': entity type '{ty}'", rule.name));
            }
        }
        for ty in scope.paired_types() {
            // An unpaired row from an ordinary producer would look like a new entity.
            if !temporal.contains(ty) || ordinary.contains(ty) {
                missing.insert(format!("rule '{}': '{ty}' needs temporal producers exclusively for previous or modified reads",rule.name));
            }
        }
        for name in scope.relations().difference(&available.relations) {
            missing.insert(format!("rule '{}': relation '{name}'", rule.name));
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "no active producer for required inputs:\n  {}\nConfigure an extractor or ingest schema and map its outputs with 'bind' or 'bind relation'.",
        missing.into_iter().collect::<Vec<_>>().join("\n  ")
    ))
}

/// Extractor package name -> model vocabularies it can affect. A producer
/// selected by a qualified binding does not confer it on a sibling producer.
pub fn fed_metamodels(
    project: &LoadedProject,
    model: &MergedModel,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut out = BTreeMap::<String, BTreeSet<String>>::new();
    for (package, supply) in automatic(project, model) {
        let names = out.entry(package.to_owned()).or_default();
        let mut types = supply.types;
        for rel in model.env.metamodels.values().flat_map(|mm| &mm.relations) {
            if supply.relations.contains(&rel.canonical) {
                types.insert(rel.receiver.clone());
                types.extend(rel.params.iter().cloned());
            }
        }
        for ty in types {
            if let Some(name) = model.env.metamodel_of(&ty) {
                names.insert(name.to_owned());
            }
        }
    }
    out
}
