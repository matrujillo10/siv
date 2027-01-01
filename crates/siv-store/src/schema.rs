//! One producer's Fact IR contract. Validate before replacing a scope and again
//! on stored rows before projection. Never use a target model as a source schema.
use crate::{Result, StoreError};
use serde_json::Value;
use siv_ir::{ast::PrimType, fact::FactRecord};
use siv_lang::{
    TypeEnv,
    typecheck::{RelationInfo, Ty},
};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone)]
pub struct ExtractorSchema {
    env: Arc<TypeEnv>,
    // None marks an ambiguous Receiver.relation. Canonical names always resolve.
    relations: BTreeMap<String, Option<RelationInfo>>,
}

impl ExtractorSchema {
    pub fn new(env: Arc<TypeEnv>) -> Self {
        let mut relations = BTreeMap::new();
        for rel in env.metamodels.values().flat_map(|m| &m.relations) {
            relations.insert(rel.canonical.clone(), Some(rel.clone()));
            if let Some((_, short)) = rel.canonical.split_once('.') {
                relations
                    .entry(short.into())
                    .and_modify(|r| *r = None)
                    .or_insert_with(|| Some(rel.clone()));
            }
        }
        Self { env, relations }
    }

    /// Resolve a validated spelling in this producer's schema. Ambiguity is
    /// diagnosed by `check_relation` before the host projects the edge.
    pub fn canonical_relation(&self, name: &str) -> Option<&str> {
        self.relations
            .get(name)?
            .as_ref()
            .map(|r| r.canonical.as_str())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.env
            .entity_fields
            .keys()
            .chain(self.relations.keys())
            .map(String::as_str)
    }

    pub(crate) fn cache_identity(&self) -> String {
        // Exclude paths, spans and hash-map iteration order from cache identity.
        let fields: Vec<_> = self
            .env
            .entity_fields
            .iter()
            .map(|(name, attrs)| {
                let attrs: Vec<_> = attrs
                    .iter()
                    .map(|(key, field)| (key, field.ty.to_string(), field.optional))
                    .collect();
                (name, self.env.subset_parent.get(name), attrs)
            })
            .collect();
        let relations: Vec<_> = self
            .env
            .metamodels
            .values()
            .flat_map(|m| &m.relations)
            .map(|r| (&r.canonical, &r.params))
            .collect();
        let enums: BTreeMap<_, _> = self.env.enums.iter().collect();
        let schema =
            serde_json::to_string(&(fields, relations, enums)).expect("schema names are strings");
        format!("extractor_output_schema/v2\0{schema}")
    }

    pub fn check_entity(
        &self,
        id: &str,
        ty: &str,
        attrs: &BTreeMap<String, Value>,
        mut error: impl FnMut(String),
    ) {
        let Some(fields) = self.env.entity_fields.get(ty) else {
            error(format!(
                "emitted entity type '{ty}' outside its declared output schema (entity '{id}')"
            ));
            return;
        };
        for (name, value) in attrs {
            let Some(field) = fields.get(name) else {
                error(format!(
                    "entity '{id}' ({ty}) emitted undeclared attribute '{name}'"
                ));
                continue;
            };
            if value.is_null() {
                if !field.optional {
                    error(format!(
                        "entity '{id}' ({ty}) required attribute '{name}' is null"
                    ));
                }
                continue;
            }
            let valid = match &field.ty {
                Ty::Prim(PrimType::String) => value.is_string(),
                Ty::Prim(PrimType::Int) => value.as_i64().is_some(),
                Ty::Prim(PrimType::Bool) => value.is_boolean(),
                Ty::Enum(e) => value
                    .as_str()
                    .is_some_and(|s| self.env.canonical_enum_variant(e, s).is_some()),
                _ => false,
            };
            if !valid {
                error(format!(
                    "entity '{id}' ({ty}) attribute '{name}' expects {}",
                    field.ty
                ));
            }
        }
        for (name, field) in fields {
            if !field.optional && !attrs.contains_key(name) {
                error(format!(
                    "entity '{id}' ({ty}) is missing required attribute '{name}' ({})",
                    field.ty
                ));
            }
        }
    }

    /// Only check endpoint types once their entities are available. A single
    /// scope can legitimately refer to entities supplied by another scope.
    pub fn check_relation<'a>(
        &self,
        name: &str,
        from: &str,
        to: &[String],
        lookup: impl Fn(&str) -> Option<&'a str>,
        mut error: impl FnMut(String),
    ) {
        let rel = match self.relations.get(name) {
            Some(Some(r)) => r,
            Some(None) => {
                error(format!(
                    "ambiguous relation '{name}' from '{from}', use Metamodel.Receiver.relation"
                ));
                return;
            }
            None => {
                error(format!(
                    "emitted relation '{name}' outside its declared output schema (from '{from}')"
                ));
                return;
            }
        };
        if to.is_empty() {
            error(format!("relation '{name}' from '{from}' has no targets"));
            return;
        }
        let mut check = |id: &str, role: &str, expected: &str| {
            if let Some(actual) = lookup(id)
                && !self.env.is_subtype(actual, expected)
            {
                error(format!(
                    "relation '{name}' expects {role} '{expected}', got '{id}' ({actual})"
                ));
            }
        };
        check(from, "receiver", &rel.receiver);
        for id in to {
            check(id, "target", &rel.params[0]);
        }
    }

    // A relation can precede its endpoints in the stream. Validate local types
    // before committing and leave cross-scope references for assembly.
    pub(crate) fn check_batch(&self, producer: &str, records: &[FactRecord]) -> Result<()> {
        let mut types = std::collections::HashMap::new();
        if records
            .iter()
            .any(|r| matches!(r, FactRecord::Relation { .. }))
        {
            for r in records {
                if let FactRecord::Entity { id, fact_type, .. } = r {
                    types.insert(id.as_str(), fact_type.as_str());
                }
            }
        }
        for record in records {
            self.check_record(producer, record, &types)?;
        }
        Ok(())
    }

    fn check_record(
        &self,
        producer: &str,
        record: &FactRecord,
        types: &std::collections::HashMap<&str, &str>,
    ) -> Result<()> {
        let mut failure = None;
        let mut error = |msg: String| {
            failure.get_or_insert(msg);
        };
        let (file, line) = match record {
            FactRecord::Header { .. } => return Ok(()),
            FactRecord::Entity {
                id,
                fact_type,
                attrs,
                source_file,
                line,
            } => {
                self.check_entity(id, fact_type, attrs, &mut error);
                (source_file, line)
            }
            FactRecord::Relation {
                name,
                from,
                to,
                source_file,
                line,
            } => {
                self.check_relation(name, from, to, |id| types.get(id).copied(), &mut error);
                (source_file, line)
            }
        };
        if let Some(msg) = failure {
            return Err(StoreError::FactSchema(format!(
                "{file}:{line}: producer '{producer}' {msg}"
            )));
        }
        Ok(())
    }
}
