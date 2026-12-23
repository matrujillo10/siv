//! Attribution of extractors to rules for the Guarantee Report (ADR-010 amendment 7).
//!
//! An extractor's declared `blind_spots` limit what it can see, so they limit every rule whose
//! facts it can produce. The Fact Store records which extractor wrote each fact; the Binder maps
//! raw fact types to metamodel types. A rule ranges over metamodels, so the metamodels an
//! extractor feeds are computed from the types it actually emitted (plus the metamodels its
//! `schema.siv` declares, which covers an extractor that emitted nothing this time). A rule is
//! attributed to every extractor that feeds one of its metamodels. This is an over-approximation:
//! it may name an extractor whose facts a given rule never reads, but it never hides one that
//! could affect it.

use crate::error::Result;
use siv_ir::ast::{Declaration, QualIdent};
use siv_ir::ir::ResolvedBinder;
use siv_lang::TypeEnv;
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

/// Metamodels (by name) a raw fact type can end up in, following the projector's rules: a direct
/// or unambiguous canonical match, plus the targets of every binding on that source type.
fn entity_type_metamodels(env: &TypeEnv, binder: &ResolvedBinder, fact_type: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut canon_types = Vec::new();
    if env.entity_fields.contains_key(fact_type) {
        canon_types.push(fact_type.to_string());
    } else if let Ok(c) = env.resolve_entity_or_subset(&[], &qual(fact_type)) {
        canon_types.push(c);
    }
    for b in binder
        .bindings
        .iter()
        .filter(|b| b.source_type == fact_type)
    {
        for t in &b.targets {
            if let Ok(c) = env.resolve_entity_or_subset(&[], &qual(t)) {
                canon_types.push(c);
            }
        }
    }
    for c in canon_types {
        if let Some(mm) = env.metamodel_of(&c) {
            out.push(mm.to_string());
        }
    }
    out
}

/// Metamodels a raw relation name can feed: its own canonical relation (if declared) and the
/// targets of every relation binding whose source resolves to it (or is spelled the same).
fn relation_metamodels(env: &TypeEnv, binder: &ResolvedBinder, name: &str) -> Vec<String> {
    let canonical = env
        .resolve_relation_by_qual(&qual(name))
        .ok()
        .map(|info| info.canonical);
    let mut infos = Vec::new();
    if let Ok(info) = env.resolve_relation_by_qual(&qual(name)) {
        infos.push(info);
    }
    for rb in &binder.relation_bindings {
        let same_source = rb.source_relation == name
            || canonical.as_deref().is_some_and(|c| {
                env.resolve_relation_by_qual(&qual(&rb.source_relation))
                    .is_ok_and(|i| i.canonical == c)
            });
        if same_source {
            for t in &rb.targets {
                if let Ok(info) = env.resolve_relation_by_qual(&qual(t)) {
                    infos.push(info);
                }
            }
        }
    }
    let mut out = Vec::new();
    for info in infos {
        for ty in std::iter::once(&info.receiver).chain(info.params.iter()) {
            if let Some(mm) = env.metamodel_of(ty) {
                out.push(mm.to_string());
            }
        }
    }
    out
}

/// `extractor_id -> metamodels it feeds` (see the module docs). `declared` lists, per extractor
/// id, the metamodels of its `schema.siv`.
pub fn fed_metamodels(
    facts: &ExtractorFacts,
    declared: &BTreeMap<String, BTreeSet<String>>,
    env: &TypeEnv,
    binder: &ResolvedBinder,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (ext, types) in &facts.types {
        let set = out.entry(ext.clone()).or_default();
        for ty in types {
            set.extend(entity_type_metamodels(env, binder, ty));
        }
    }
    for (ext, names) in &facts.relations {
        let set = out.entry(ext.clone()).or_default();
        for name in names {
            set.extend(relation_metamodels(env, binder, name));
        }
    }
    for (ext, mms) in declared {
        out.entry(ext.clone())
            .or_default()
            .extend(mms.iter().cloned());
    }
    out
}

/// Names of the metamodels declared by an extractor's `schema.siv`.
pub fn schema_metamodels(file: Option<&siv_ir::ast::SivFile>) -> BTreeSet<String> {
    file.map(|f| {
        f.declarations
            .iter()
            .filter_map(|d| match d {
                Declaration::Metamodel(m) => Some(m.name.clone()),
                _ => None,
            })
            .collect()
    })
    .unwrap_or_default()
}
