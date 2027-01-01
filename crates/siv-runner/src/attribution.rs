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
use siv_store::{ExtractorSchema, FactStore, store::FactDigests};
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

/// Reports need the number of physical rows per package. Grouping only on
/// extractor_id lets SQLite use existing covering indexes on a cache-only
/// store. Unqualified table names include any attached manual inputs.
pub(crate) fn report_counts(store: &FactStore) -> Result<BTreeMap<String, (usize, usize)>> {
    let mut stmt = store.connection().prepare(
        "SELECT extractor_id, COUNT(*), 0 FROM raw_entities GROUP BY extractor_id
         UNION ALL
         SELECT extractor_id, 0, COUNT(*) FROM raw_relations GROUP BY extractor_id",
    )?;
    let mut counts = BTreeMap::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (entities, relations) = counts.entry(row.get::<_, String>(0)?).or_insert((0, 0));
        *entities += row.get::<_, i64>(1)?.max(0) as usize;
        *relations += row.get::<_, i64>(2)?.max(0) as usize;
    }
    Ok(counts)
}

#[test]
fn totals_match_detailed_inventory_across_scopes_and_attached_inputs() {
    let store = FactStore::open_in_memory().unwrap();
    assert!(report_counts(&store).unwrap().is_empty());
    let conn = store.connection();
    conn.execute_batch(
        r#"INSERT INTO raw_entities VALUES
          ('one','a','n','N','{}','a',1), ('one','b','m','M','{}','b',1),
          ('two','a','p','P','{}','a',1);
         INSERT INTO raw_relations VALUES
          ('one','a','links','n','["m","n"]','a',2),
          ('one','a','links','n','["m","n"]','a',2),
          ('three','a','uses','p','["m"]','a',2);"#,
    )
    .unwrap();
    for manual in [false, true] {
        if manual {
            // Mirror the project's union views without creating an on-disk cache.
            conn.execute_batch(
                r#"ATTACH ':memory:' AS inputs;
                 CREATE TABLE inputs.raw_entities AS SELECT * FROM main.raw_entities WHERE 0;
                 CREATE TABLE inputs.raw_relations AS SELECT * FROM main.raw_relations WHERE 0;
                 INSERT INTO inputs.raw_entities VALUES ('one','c','q','Q','{}','c',1);
                 INSERT INTO inputs.raw_relations VALUES ('one','c','uses','q','["m"]','c',2);
                 CREATE TEMP VIEW raw_entities AS SELECT * FROM main.raw_entities UNION ALL SELECT * FROM inputs.raw_entities;
                 CREATE TEMP VIEW raw_relations AS SELECT * FROM main.raw_relations UNION ALL SELECT * FROM inputs.raw_relations;"#,
            ).unwrap();
        }
        let inventory = extractor_facts(&store).unwrap();
        let counts = report_counts(&store).unwrap();
        assert_eq!(counts.len(), 3);
        for (package, (entities, relations)) in &counts {
            assert_eq!(
                *entities,
                inventory.entity_counts.get(package).copied().unwrap_or(0)
            );
            assert_eq!(
                *relations,
                inventory.relation_counts.get(package).copied().unwrap_or(0)
            );
        }
        let expected = if manual { 3 } else { 2 };
        assert_eq!(counts["one"], (expected, expected));
    }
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

/// The same reachability check serves both static coverage (all declarations)
/// and incremental invalidation (a single emitted type or relation).
#[derive(Clone, Copy)]
enum Source<'a> {
    All,
    Entity(&'a str),
    Relation(&'a str),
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
        Self::selected(project, model, schema, alias, manual, Source::All)
    }

    fn selected(
        project: &LoadedProject,
        model: &MergedModel,
        schema: &TypeEnv,
        alias: &str,
        manual: bool,
        source: Source<'_>,
    ) -> Self {
        let env = &model.env;
        let mut out = Self::default();
        let owned = |src: &BoundSource| src.alias == alias && src.manual == manual;
        let includes_type = |ty: &str| match source {
            Source::All => true,
            Source::Entity(raw) => raw == ty,
            Source::Relation(_) => false,
        };
        let includes_relation = |name: &str| match source {
            Source::All => true,
            Source::Relation(raw) => raw == name,
            Source::Entity(_) => false,
        };
        for ty in schema.entity_fields.keys() {
            if includes_type(ty) && env.entity_fields.contains_key(ty) {
                out.add_type(env, ty);
            }
        }
        for class in &model.bound_classes {
            if project
                .binding_sources
                .entities
                .get(&class.source_type)
                .is_some_and(|src| owned(src) && includes_type(&src.name))
            {
                for ty in &class.targets {
                    out.add_type(env, ty);
                }
            }
        }

        for rel in schema.metamodels.values().flat_map(|mm| &mm.relations) {
            if includes_relation(&rel.canonical)
                && env.resolve_relation_by_qual(&qual(&rel.canonical)).is_ok()
            {
                out.relations.insert(rel.canonical.clone());
            }
        }
        for binding in &project.resolved_binder.relation_bindings {
            if project
                .binding_sources
                .relations
                .get(&binding.source_relation)
                .is_some_and(|src| owned(src) && includes_relation(&src.name))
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
/// Record dual-snapshot classes for L1 using the resolved producer, never
/// the target type or a guess based on the source spelling.
pub fn check_supply(
    project: &LoadedProject,
    model: &mut MergedModel,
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
        let historical = |src: &BoundSource| {
            !src.manual
                && project.runtime.extractors.contains_key(&src.alias)
                && project
                    .extractors
                    .get(&src.alias)
                    .is_some_and(|pkg| pkg.manifest.extractor.temporal)
        };
        let sources = &project.binding_sources.entities;
        for class in &mut model.bound_classes {
            class.temporal = needs_pairs && sources.get(&class.source_type).is_some_and(historical);
        }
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

/// Select raw groups by the vocabulary they can supply, including empty-to-
/// populated changes. Include the producer, group kind and original name in
/// each key. A raw relation can be written either in full or abbreviated.
#[derive(serde::Serialize)]
pub(crate) struct Group<'a> {
    producer: &'a str,
    relation: bool,
    name: &'a str,
    digest: &'a str,
    #[serde(skip)]
    supply: Supply,
}

impl<'a> Group<'a> {
    pub(crate) fn touches(&self, scope: &InputScope) -> bool {
        !scope.types().is_disjoint(&self.supply.types)
            || !scope.relations().is_disjoint(&self.supply.relations)
    }

    pub(crate) fn collect(
        project: &LoadedProject,
        model: &MergedModel,
        facts: &'a FactDigests,
    ) -> Option<Vec<Self>> {
        let mut producers = BTreeMap::new();
        let automatic = project
            .extractors
            .iter()
            .filter(|(alias, _)| project.runtime.extractors.contains_key(*alias))
            .map(|(alias, p)| (&p.manifest.package.name, (alias, &p.schema, false)));
        let manual = project
            .ingest_schemas
            .iter()
            .map(|(id, schema)| (id, (id, schema, true)));
        for (id, producer) in automatic.chain(manual) {
            // A legacy manual scope can share a package name. Grouped
            // digests cannot distinguish those rows, so use all facts.
            if producers.insert(id.as_str(), producer).is_some() {
                return None;
            }
        }
        let mut groups = Vec::new();
        for (relation, all) in [(false, &facts.entities), (true, &facts.relations)] {
            for (producer, names) in all {
                let &(alias, env, manual) = producers.get(producer.as_str())?;
                let schema = relation.then(|| ExtractorSchema::new(env.clone()));
                for (name, digest) in names {
                    let source = if let Some(schema) = &schema {
                        Source::Relation(schema.canonical_relation(name)?)
                    } else {
                        if !env.entity_fields.contains_key(name) {
                            return None;
                        }
                        Source::Entity(name)
                    };
                    groups.push(Self {
                        producer,
                        relation,
                        name,
                        digest,
                        supply: Supply::selected(project, model, env, alias, manual, source),
                    });
                }
            }
        }
        Some(groups)
    }
}
