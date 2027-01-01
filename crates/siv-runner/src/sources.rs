//! Resolve schema ownership from the store's scope metadata. A legacy manual
//! scope may share a package name with a live extractor but has its own contract.
use siv_pkg::LoadedProject;
use siv_store::{ExtractorSchema, FactStore, RawEntity, RawRelation, Result, StoreError};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(crate) struct Sources<'a> {
    automatic: BTreeMap<&'a str, ExtractorSchema>,
    manual: BTreeMap<&'a str, ExtractorSchema>,
    scopes: BTreeMap<String, HashSet<String>>,
}

impl<'a> Sources<'a> {
    pub(crate) fn new(project: &'a LoadedProject, store: &FactStore) -> Result<Self> {
        let mut sources = Self {
            automatic: project
                .extractors
                .iter()
                .filter(|(alias, _)| project.runtime.extractors.contains_key(*alias))
                .map(|(_, p)| {
                    (
                        p.manifest.package.name.as_str(),
                        ExtractorSchema::new(p.schema.clone()),
                    )
                })
                .collect(),
            manual: project
                .ingest_schemas
                .iter()
                .map(|(id, schema)| (id.as_str(), ExtractorSchema::new(schema.clone())))
                .collect(),
            scopes: BTreeMap::new(),
        };
        let mut stmt = store.connection().prepare("SELECT extractor_id, scope_key FROM cache_entries WHERE extractor_version='manual' ORDER BY extractor_id, scope_key")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (id, scope) = row?;
            if !sources.manual.contains_key(id.as_str()) {
                return Err(StoreError::FactSchema(format!(
                    "stored {}",
                    siv_pkg::loader::missing_ingest_schema(&id)
                )));
            }
            sources.scopes.entry(id).or_default().insert(scope);
        }
        Ok(sources)
    }

    pub(crate) fn is_manual(&self, id: &str, scope: &str) -> bool {
        self.scopes.get(id).is_some_and(|keys| keys.contains(scope))
    }

    fn schema(&self, id: &str, scope: &str) -> Result<&ExtractorSchema> {
        let manual = self.is_manual(id, scope);
        let map = if manual {
            &self.manual
        } else {
            &self.automatic
        };
        map.get(id).ok_or_else(|| {
            StoreError::FactSchema(format!(
                "no active schema for producer '{id}' in scope '{scope}'"
            ))
        })
    }

    pub(crate) fn check_entity(&self, e: &RawEntity) -> Result<()> {
        let mut failure = None;
        self.schema(&e.extractor_id, &e.scope_key)?.check_entity(
            &e.id,
            &e.fact_type,
            &e.attrs,
            |msg| {
                failure.get_or_insert_with(|| {
                    StoreError::FactSchema(format!(
                        "{}:{}: producer '{}' {msg}",
                        e.source_file, e.line, e.extractor_id
                    ))
                });
            },
        );
        failure.map_or(Ok(()), Err)
    }

    pub(crate) fn check_relations(
        &self,
        entities: &[RawEntity],
        relations: &mut [RawRelation],
    ) -> Result<()> {
        if relations.is_empty() {
            return Ok(());
        }
        // Endpoint types from other producers belong to their own schema. The
        // binder checks model types after assembly across producer boundaries.
        let types: HashMap<_, _> = entities
            .iter()
            .map(|e| {
                (
                    (
                        e.extractor_id.as_str(),
                        self.is_manual(&e.extractor_id, &e.scope_key),
                        e.id.as_str(),
                    ),
                    e.fact_type.as_str(),
                )
            })
            .collect();
        for r in relations {
            let mut failure = None;
            let schema = self.schema(&r.extractor_id, &r.scope_key)?;
            let manual = self.is_manual(&r.extractor_id, &r.scope_key);
            schema.check_relation(
                &r.name,
                &r.from_id,
                &r.to_ids,
                |id| types.get(&(r.extractor_id.as_str(), manual, id)).copied(),
                |msg| {
                    failure.get_or_insert_with(|| {
                        StoreError::FactSchema(format!(
                            "{}:{}: producer '{}' {msg}",
                            r.source_file, r.line, r.extractor_id
                        ))
                    });
                },
            );
            if let Some(error) = failure {
                return Err(error);
            }
            if let Some(canonical) = schema.canonical_relation(&r.name)
                && canonical != r.name
            {
                r.name = canonical.to_owned();
            }
        }
        Ok(())
    }
}
