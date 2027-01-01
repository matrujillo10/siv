//! Least-privilege `BackendInput` construction (ADR-005, "Strict least-privilege projection").
//!
//! Executable backends attach only to opaque rules. They receive current facts from the
//! declared metamodels. A temporal rule runs in the built-in engine and cannot be represented
//! by the single-snapshot backend protocol. The formal scope calculation remains useful for
//! dependency tracking and for inspecting ordinary declarative rules:
//!
//! * **entities**: those that are members of a type the rule quantifies over (`for`, `forall`,
//!   `exists`, `count`, `sum`, ...), of the `avoiding` type of a `reaches`, or of an endpoint type
//!   (receiver / target) of a relation the rule uses. Each carries only the canonical types of
//!   that set it is a member of, its source location, and
//! * **attributes**: only the fields the rule reads (`x.f`, `has(x.f)`) on a type that entity is a
//!   member of, so an entity that is merely a relation endpoint carries none;
//! * **relations**: only the tuples of the relations the rule uses whose two endpoints are both
//!   projected entities;
//! * **params**: the rule's resolved parameters, unchanged.
//!
//! An `opaque` rule has no formula to narrow by. An empty metamodel list yields an empty input.
//!
//! The output is deterministic: entities by id, types and attributes by name, relation tuples by
//! `(relation, from, to)`. The CLI (`siv run`) and the L2 certifier call
//! [`build_least_privilege_input`] with the same [`RuleSubject`], so a
//! Back-end is certified on exactly the input shape it receives in production.

use crate::certification::RuleSubject;
use crate::error::Result;
use rusqlite::Connection;
use siv_ir::backend::{BACKEND_SCHEMA_VERSION, BackendInput, ProjectedEntity, ProjectedRelation};
use siv_ir::ir::{CoreFormula, CoreTerm};
use siv_lang::TypeEnv;
use siv_solver::MergedRule;
use std::collections::{BTreeMap, BTreeSet};

/// What a rule is allowed to see: canonical types, the attributes read per type, and relations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputScope {
    types: BTreeSet<String>,
    /// Current domains whose members need explicit cross-snapshot correspondence.
    paired: BTreeSet<String>,
    attrs: BTreeMap<String, BTreeSet<String>>,
    /// Fields read through a variable whose type could not be resolved (never expected from a
    /// type-checked rule); granted to every projected entity so the scope can only over-share.
    unscoped_attrs: BTreeSet<String>,
    relations: BTreeSet<String>,
}

impl InputScope {
    /// Scope of the rule a Back-end is attached to.
    pub fn for_subject(subject: RuleSubject<'_>, env: &TypeEnv) -> Self {
        match subject {
            RuleSubject::Formal(rule) => Self::for_rule(rule, env),
            RuleSubject::Opaque { metamodels, .. } => Self::for_metamodels(metamodels, env),
        }
    }

    /// Scope derived from a formal rule's lowered formula (and `for` variables / `when` guard).
    pub fn for_rule(rule: &MergedRule, env: &TypeEnv) -> Self {
        let mut scope = Self::default();
        let mut vars: Vec<(String, String)> = Vec::new();
        for (var, ty) in &rule.for_vars {
            scope.bind(&mut vars, var, ty);
        }
        scope.walk_formula(&rule.formula, &mut vars, env);
        if let Some(guard) = &rule.when_guard {
            scope.walk_formula(guard, &mut vars, env);
        }
        scope
    }

    /// Scope of an `opaque` rule: every type, declared field and relation of its metamodels.
    pub fn for_metamodels(metamodels: &[String], env: &TypeEnv) -> Self {
        let mut scope = Self::default();
        for name in metamodels {
            let Some(mm) = env.metamodels.get(name) else {
                continue;
            };
            let canonicals = mm
                .entities
                .values()
                .map(|e| &e.canonical)
                .chain(mm.subsets.values().map(|s| &s.canonical));
            for ty in canonicals {
                scope.types.insert(ty.clone());
                if let Some(fields) = env.entity_fields.get(ty) {
                    scope
                        .attrs
                        .entry(ty.clone())
                        .or_default()
                        .extend(fields.keys().cloned());
                }
            }
        }
        // A relation belongs to the metamodel of its receiver (the first segment of its
        // canonical name), wherever it is declared.
        for mm in env.metamodels.values() {
            for rel in &mm.relations {
                let owner = rel.canonical.split('.').next().unwrap_or_default();
                if metamodels.iter().any(|m| m == owner) {
                    scope.relations.insert(rel.canonical.clone());
                }
            }
        }
        scope
    }

    /// Canonical types whose entities are projected.
    pub fn types(&self) -> &BTreeSet<String> {
        &self.types
    }

    pub(crate) fn paired_types(&self) -> impl Iterator<Item = &str> {
        self.paired.iter().map(String::as_str)
    }

    /// Both snapshots use the candidate metamodel and bindings. Keep the
    /// need for paired inputs distinct from the canonical dependency name.
    fn bind(&mut self, vars: &mut Vec<(String, String)>, var: &str, ty: &str) {
        let canonical = if let Some(base) = siv_ir::ir::previous_base(ty) {
            self.paired.insert(base.to_owned());
            base
        } else {
            ty
        };
        self.types.insert(canonical.to_owned());
        vars.push((var.to_owned(), canonical.to_owned()));
    }

    fn require_pair(&mut self, vars: &[(String, String)], var: &str) {
        if let Some((_, ty)) = vars.iter().rev().find(|(v, _)| v == var) {
            self.paired.insert(ty.clone());
        }
    }

    /// Canonical names of the relations whose tuples are projected.
    pub fn relations(&self) -> &BTreeSet<String> {
        &self.relations
    }

    /// Fields read on entities of `ty`.
    pub fn attrs_of(&self, ty: &str) -> Option<&BTreeSet<String>> {
        self.attrs.get(ty)
    }

    fn add_relation(&mut self, canonical: &str, env: &TypeEnv) {
        self.relations.insert(canonical.to_string());
        // The tuples are only meaningful with their endpoints: their receiver and target types.
        for mm in env.metamodels.values() {
            for rel in mm.relations.iter().filter(|r| r.canonical == canonical) {
                self.types.insert(rel.receiver.clone());
                self.types.extend(rel.params.iter().cloned());
            }
        }
    }

    fn read_attr(&mut self, vars: &[(String, String)], var: &str, field: &str) {
        match vars.iter().rev().find(|(v, _)| v == var) {
            Some((_, ty)) => {
                self.attrs
                    .entry(ty.clone())
                    .or_default()
                    .insert(field.to_string());
            }
            None => {
                self.unscoped_attrs.insert(field.to_string());
            }
        }
    }

    fn walk_formula(&mut self, f: &CoreFormula, vars: &mut Vec<(String, String)>, env: &TypeEnv) {
        match f {
            CoreFormula::BoolLit(_) => {}
            CoreFormula::Not(inner) => self.walk_formula(inner, vars, env),
            CoreFormula::And(parts) | CoreFormula::Or(parts) => {
                for p in parts {
                    self.walk_formula(p, vars, env);
                }
            }
            CoreFormula::Implies(a, b) => {
                self.walk_formula(a, vars, env);
                self.walk_formula(b, vars, env);
            }
            CoreFormula::Forall { var, ty, body } | CoreFormula::Exists { var, ty, body } => {
                self.bind(vars, var, ty);
                self.walk_formula(body, vars, env);
                vars.pop();
            }
            CoreFormula::Rel { name, .. } => self.add_relation(name, env),
            CoreFormula::Reaches { via, avoiding, .. } => {
                self.add_relation(via, env);
                if let Some(av) = avoiding {
                    self.types.insert(av.clone());
                }
            }
            CoreFormula::Temporal { var, .. } => self.require_pair(vars, var),
            CoreFormula::HasPrevious { var, field } => {
                self.require_pair(vars, var);
                self.read_attr(vars, var, field)
            }
            CoreFormula::Has { var, field } => self.read_attr(vars, var, field),
            CoreFormula::Cmp { left, right, .. } => {
                self.walk_term(left, vars, env);
                self.walk_term(right, vars, env);
            }
        }
    }

    fn walk_term(&mut self, t: &CoreTerm, vars: &mut Vec<(String, String)>, env: &TypeEnv) {
        match t {
            CoreTerm::PreviousAttr { var, field } => {
                self.require_pair(vars, var);
                self.read_attr(vars, var, field)
            }
            CoreTerm::Attr { var, field } => self.read_attr(vars, var, field),
            CoreTerm::Var(_) | CoreTerm::Literal(_) => {}
            CoreTerm::Arith { left, right, .. } => {
                self.walk_term(left, vars, env);
                self.walk_term(right, vars, env);
            }
            CoreTerm::Scale { term, .. } => self.walk_term(term, vars, env),
            CoreTerm::Count { var, ty, filter } => {
                self.bind(vars, var, ty);
                if let Some(f) = filter {
                    self.walk_formula(f, vars, env);
                }
                vars.pop();
            }
            CoreTerm::Aggregate {
                value,
                var,
                ty,
                filter,
                ..
            } => {
                self.bind(vars, var, ty);
                self.walk_term(value, vars, env);
                if let Some(f) = filter {
                    self.walk_formula(f, vars, env);
                }
                vars.pop();
            }
        }
    }
}

/// Builds the [`BackendInput`] of the Back-end attached to `subject` from the projected SQLite
/// `TEMP` metamodel tables, restricted to the rule's [`InputScope`] (see the module docs).
///
/// `params` are the rule's resolved parameters (empty for opaque rules) and are passed through.
pub fn build_least_privilege_input(
    conn: &Connection,
    subject: RuleSubject<'_>,
    env: &TypeEnv,
    params: BTreeMap<String, serde_json::Value>,
) -> Result<BackendInput> {
    // Loading rejects executable manifests on every declarative rule. Direct library
    // callers must not silently lose an entire snapshot when inspecting a formal rule.
    if let RuleSubject::Formal(rule) = subject
        && env.rules.get(&rule.name).is_some_and(|sig| sig.temporal)
    {
        return Err(crate::RunnerError::TemporalBackendInput(rule.name.clone()));
    }
    let scope = InputScope::for_subject(subject, env);

    // Membership of each projected entity, restricted to the types the rule can see.
    let mut entity_types: BTreeMap<String, Vec<String>> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT entity_id, canonical_type FROM mm_members ORDER BY entity_id, canonical_type",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for r in rows {
            let (eid, cty) = r?;
            if scope.types.contains(&cty) {
                entity_types.entry(eid).or_default().push(cty);
            }
        }
    }

    let mut locations: BTreeMap<String, (String, usize)> = BTreeMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, source_file, line FROM mm_entities")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?.max(0) as usize,
            ))
        })?;
        for r in rows {
            let (id, file, line) = r?;
            if entity_types.contains_key(&id) {
                locations.insert(id, (file, line));
            }
        }
    }

    let mut entity_attrs: BTreeMap<String, BTreeMap<String, serde_json::Value>> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT entity_id, attr_name, val_text, val_int, val_bool FROM mm_attrs \
             ORDER BY entity_id, attr_name",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<i64>>(4)?,
            ))
        })?;
        for r in rows {
            let (eid, name, vt, vi, vb) = r?;
            let Some(types) = entity_types.get(&eid) else {
                continue;
            };
            let allowed = scope.unscoped_attrs.contains(&name)
                || types
                    .iter()
                    .any(|t| scope.attrs.get(t).is_some_and(|a| a.contains(&name)));
            if !allowed {
                continue;
            }
            let value = if let Some(b) = vb {
                serde_json::Value::Bool(b != 0)
            } else if let Some(i) = vi {
                serde_json::Value::from(i)
            } else if let Some(t) = vt {
                serde_json::Value::String(t)
            } else {
                serde_json::Value::Null
            };
            entity_attrs.entry(eid).or_default().insert(name, value);
        }
    }

    let entities: Vec<ProjectedEntity> = entity_types
        .into_iter()
        .map(|(id, types)| {
            let (source_file, line) = locations.remove(&id).unwrap_or_default();
            ProjectedEntity {
                attrs: entity_attrs.remove(&id).unwrap_or_default(),
                id,
                types,
                source_file,
                line,
            }
        })
        .collect();

    let projected_ids: BTreeSet<&str> = entities.iter().map(|e| e.id.as_str()).collect();
    let mut relations = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT canonical_rel, from_id, to_id FROM mm_rels \
             ORDER BY canonical_rel, from_id, to_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for r in rows {
            let (name, from, to) = r?;
            if scope.relations.contains(&name)
                && projected_ids.contains(from.as_str())
                && projected_ids.contains(to.as_str())
            {
                relations.push(ProjectedRelation { name, from, to });
            }
        }
    }

    Ok(BackendInput {
        schema_version: BACKEND_SCHEMA_VERSION,
        rule: subject.name().to_string(),
        params,
        entities,
        relations,
    })
}
