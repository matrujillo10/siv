use crate::error::{Result, RunnerError};
use rusqlite::params;
use siv_ir::ast::{
    ArithOp, CmpOp, Expr, ExprKind, Literal, PrimType, QualIdent, UnclassifiedPolicy,
};
use siv_ir::ir::ResolvedBinder;
use siv_ir::verdict::{
    BackendVerdict, DataQualityGroup, ErrorDetail, ErrorKind, L2Tier, Regime, UnboundRelation,
    UnclassifiedFinding, VerdictStatus,
};
use siv_lang::TypeEnv;
use siv_lang::typecheck::{RelationInfo, Ty};
use siv_store::{FactStore, RawEntity, RawRelation};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Maximum number of individual entity examples retained per `(canonical_type, field)` data-quality group.
pub const MAX_DQ_EXAMPLES: usize = 5;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ProjectionResult {
    pub projected_entities: usize,
    pub projected_relations: usize,
    pub unclassified: Vec<UnclassifiedFinding>,
    /// Raw relation names that bound to nothing, sorted by name (see [`UnboundRelation`]).
    pub unbound_relations: Vec<UnboundRelation>,
    pub data_quality_errors: Vec<DataQualityGroup>,
}

impl ProjectionResult {
    pub fn format_data_quality_summary(&self) -> String {
        format_dq_groups(&self.data_quality_errors)
    }
}

/// Formats a bounded, grouped summary of data-quality errors.
pub fn format_dq_groups(groups: &[DataQualityGroup]) -> String {
    groups
        .iter()
        .map(|g| {
            let extra = g.count.saturating_sub(g.examples.len());
            let suffix = if extra > 0 {
                format!(", ... (+{extra} more)")
            } else {
                String::new()
            };
            format!(
                "{}.{} (expected {}, {} entity error(s): {}{suffix})",
                g.canonical_type,
                g.field,
                g.expected_ty,
                g.count,
                g.examples.join("; ")
            )
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Returns a per-rule `ERROR` verdict if any projected data-quality issue touches one of the
/// rule's declared metamodels, isolating bad data to affected rules while leaving unrelated rules
/// free to evaluate normally.
pub fn data_quality_verdict_for_rule(
    rule_name: &str,
    rule_metamodels: &[String],
    groups: &[DataQualityGroup],
) -> Option<BackendVerdict> {
    let relevant: Vec<DataQualityGroup> = groups
        .iter()
        .filter(|g| {
            g.canonical_type
                .split('.')
                .next()
                .is_some_and(|mm| rule_metamodels.iter().any(|m| m == mm))
        })
        .cloned()
        .collect();
    if relevant.is_empty() {
        return None;
    }
    let summary = format_dq_groups(&relevant);
    Some(BackendVerdict {
        backend_id: format!("projection:{rule_name}"),
        rule: rule_name.to_string(),
        regime: Regime::ExactStatic,
        l2_tier: L2Tier::DeclarativeExact,
        status: VerdictStatus::Error,
        blocking_no_evidence: false,
        entities_evaluated: None,
        coverage_kind: siv_ir::verdict::CoverageKind::Unknown,
        findings: Vec::new(),
        error: Some(ErrorDetail {
            kind: ErrorKind::DataQuality,
            backend_id: format!("projection:{rule_name}"),
            elapsed_ms: 0,
            timeout_ms: 0,
            stderr_excerpt: summary,
        }),
        blind_spots: Vec::new(),
    })
}

/// Projects raw extracted facts in `FactStore` through the resolved project `Binder`
/// into ephemeral SQLite `TEMP` metamodel tables (`mm_entities`, `mm_members`, `mm_bound_classes`,
/// `mm_attrs`, `mm_rels`) and enforces `unclassified` policies.
pub fn project_binder_to_sqlite(
    store: &mut FactStore,
    env: &TypeEnv,
    binder: &ResolvedBinder,
) -> Result<ProjectionResult> {
    project_binder(store, env, binder, false, None, &mut Default::default())
}

pub(crate) fn project_binder(
    store: &mut FactStore,
    env: &TypeEnv,
    binder: &ResolvedBinder,
    comparable: bool,
    project: Option<&siv_pkg::LoadedProject>,
    timing: &mut crate::profile::Breakdown,
) -> Result<ProjectionResult> {
    let schemas = project
        .map(|project| crate::sources::Sources::new(project, store))
        .transpose()?;
    let raw_entities = store.load_entities_checked(|entity| match &schemas {
        Some(sources) => sources.check_entity(entity),
        None => Ok(()),
    })?;
    timing.mark("read_entities");
    let mut raw_relations = store.load_all_relations()?;
    if let Some(sources) = &schemas {
        sources.check_relations(&raw_entities, &mut raw_relations)?;
    }
    let is_manual =
        |id: &str, scope: &str| schemas.as_ref().is_some_and(|s| s.is_manual(id, scope));
    let entity_source =
        |selector: &str| project.and_then(|p| p.binding_sources.entities.get(selector));
    timing.mark("read_relations");

    let conn = store.connection_mut();
    crate::temporal::clear_pairs(conn)?;
    let schema = if comparable { "main" } else { "temp" };
    // Projected tables are rebuilt every run. Keep one B-tree per primary key
    // instead of maintaining a second copy indexed by an unused SQLite rowid.
    conn.execute_batch(&format!(
        r#"
        DROP TABLE IF EXISTS {schema}.mm_entities;
        DROP TABLE IF EXISTS {schema}.mm_members;
        DROP TABLE IF EXISTS {schema}.mm_bound_classes;
        DROP TABLE IF EXISTS {schema}.mm_attrs;
        DROP TABLE IF EXISTS {schema}.mm_rels;

        CREATE TABLE {schema}.mm_entities (
            id TEXT PRIMARY KEY,
            source_file TEXT NOT NULL,
            line INTEGER NOT NULL
        ) WITHOUT ROWID;

        CREATE TABLE {schema}.mm_members (
            canonical_type TEXT NOT NULL,
            entity_id TEXT NOT NULL,
            PRIMARY KEY (canonical_type, entity_id)
        ) WITHOUT ROWID;
        CREATE INDEX {schema}.idx_mm_members_entity ON mm_members (entity_id);

        CREATE TABLE {schema}.mm_bound_classes (
            bc_id TEXT NOT NULL,
            entity_id TEXT NOT NULL,
            PRIMARY KEY (bc_id, entity_id)
        ) WITHOUT ROWID;

        CREATE TABLE {schema}.mm_attrs (
            entity_id TEXT NOT NULL,
            attr_name TEXT NOT NULL,
            val_text TEXT,
            val_int INTEGER,
            val_bool INTEGER,
            PRIMARY KEY (entity_id, attr_name)
        ) WITHOUT ROWID;

        CREATE TABLE {schema}.mm_rels (
            canonical_rel TEXT NOT NULL,
            from_id TEXT NOT NULL,
            to_id TEXT NOT NULL
        );
        "#
    ))?;

    timing.mark("schema_and_indexes");

    // Every filter must be inside the filter language: fail loudly before touching any entity.
    for b in &binder.bindings {
        if let Some(f) = &b.filter {
            validate_attr_filter(f)?;
        }
        for ex in &b.exclusions {
            validate_attr_filter(&ex.exclude_where)?;
        }
    }

    let all_mms: Vec<String> = Vec::new();
    // Type resolution and the enum view seen by each filter depend only on the
    // source type and binding, so compute them once per projection.
    let mut direct_types: HashMap<&str, Option<String>> = HashMap::new();
    for raw in &raw_entities {
        direct_types.entry(&raw.fact_type).or_insert_with(|| {
            if env.entity_fields.contains_key(&raw.fact_type) {
                return Some(raw.fact_type.clone());
            }
            let qi = QualIdent::new(
                raw.fact_type.split('.').map(String::from).collect(),
                siv_ir::Span::default(),
            );
            env.resolve_entity_or_subset(&all_mms, &qi).ok()
        });
    }
    struct BindingPlan<'a> {
        bc_id: String,
        binding: &'a siv_ir::ir::ResolvedBinding,
        producer: Option<&'a siv_pkg::BoundSource>,
        targets: Vec<String>,
        filter_fields: EnumFields,
    }
    let mut by_source: HashMap<&str, Vec<BindingPlan<'_>>> = HashMap::new();
    for (idx, binding) in binder.bindings.iter().enumerate() {
        let bc_id = binding
            .qualified_name
            .clone()
            .unwrap_or_else(|| format!("bind_{idx}_{}", binding.source_type));
        let targets: Vec<String> = binding
            .targets
            .iter()
            .filter_map(|t| {
                let qi = QualIdent::new(
                    t.split('.').map(String::from).collect(),
                    binding.defined_in.clone(),
                );
                env.resolve_entity_or_subset(&all_mms, &qi).ok()
            })
            .collect();
        let producer = entity_source(&binding.source_type);
        let source = producer.map_or(binding.source_type.as_str(), |p| p.name.as_str());
        let mut filter_types = targets.clone();
        if let Some(Some(ty)) = direct_types.get(source) {
            filter_types.push(ty.clone());
        }
        filter_types.sort();
        filter_types.dedup();
        by_source.entry(source).or_default().push(BindingPlan {
            bc_id,
            binding,
            producer,
            targets,
            filter_fields: enum_fields_of(env, &filter_types),
        });
    }

    // Detect cross-extractor entity ID collisions before projecting so distinct entities never silently merge
    let mut entity_index = HashMap::with_capacity(raw_entities.len());
    for (index, raw) in raw_entities.iter().enumerate() {
        if let Some(previous) = entity_index.insert(raw.id.as_str(), index) {
            let prev = &raw_entities[previous];
            if prev.extractor_id != raw.extractor_id {
                return Err(RunnerError::EntityIdCollision(format!(
                    "entity ID '{}' was emitted by both extractor '{}' ({}) and extractor '{}' ({}); prefix entity IDs with a unique namespace per extractor",
                    raw.id, prev.extractor_id, prev.fact_type, raw.extractor_id, raw.fact_type
                )));
            }
        }
    }

    // One slot per raw entity, including those with no memberships. Reuse
    // the collision index for endpoint lookup and traverse slots in raw order
    // for both classification and validation, without copying entity ids.
    #[derive(Clone, Default)]
    struct Membership<'a> {
        types: Vec<&'a str>,
        classified: bool,
    }
    let mut memberships = vec![Membership::default(); raw_entities.len()];
    // Only consulted when no other binding supplies the required membership.
    let mut exclusions: HashMap<&str, HashSet<&str>> = HashMap::new();
    let tx = conn.transaction()?;
    let mut filter_errors: Vec<FilterEvalFailure> = Vec::new();

    let mut insert_entity =
        tx.prepare("INSERT INTO mm_entities (id, source_file, line) VALUES (?1, ?2, ?3)")?;
    let mut insert_member =
        tx.prepare("INSERT OR IGNORE INTO mm_members (canonical_type, entity_id) VALUES (?1, ?2)")?;
    let mut insert_class =
        tx.prepare("INSERT OR IGNORE INTO mm_bound_classes (bc_id, entity_id) VALUES (?1, ?2)")?;
    for (raw, membership) in raw_entities.iter().zip(&mut memberships) {
        insert_entity.execute(params![raw.id, raw.source_file, raw.line as i64])?;

        // 1. Direct canonical or unambiguous short entity/subset name.
        if let Some(Some(canon)) = direct_types.get(raw.fact_type.as_str()) {
            insert_member_with_ancestors(
                &mut insert_member,
                env,
                canon,
                &raw.id,
                &mut membership.types,
            )?;
            membership.classified = true;
        }

        // 2. Preserve declaration order within each source type. Only a matching
        // binding can change the entity's final types and stored enum spelling.
        let Some(plans) = by_source.get(raw.fact_type.as_str()) else {
            continue;
        };
        for BindingPlan {
            bc_id,
            binding,
            producer,
            targets,
            filter_fields,
        } in plans
        {
            if producer.is_some_and(|p| {
                p.extractor_id != raw.extractor_id
                    || p.manual != is_manual(&raw.extractor_id, &raw.scope_key)
            }) {
                continue;
            }
            let filter_attrs = canonicalize_enum_attrs(env, filter_fields, &raw.attrs);
            let (matched, excluded) = match binding_decision(env, binding, &filter_attrs) {
                Ok(decision) => decision,
                Err(err) => {
                    // The filter cannot be decided for this entity (exact `i64` arithmetic
                    // overflowed): never guess a classification. The entity is recorded as a
                    // data-quality error on the binding's targets (-> `ERROR` on the affected
                    // rules) and is not projected through this binding. It still counts as
                    // classified so the failure is not echoed as an `unclassified` finding.
                    membership.classified = true;
                    filter_errors.push(FilterEvalFailure {
                        bc_id: bc_id.clone(),
                        targets: if targets.is_empty() {
                            vec![binding.source_type.clone()]
                        } else {
                            targets.clone()
                        },
                        example: format!("'{}' ({}:{}) {err}", raw.id, raw.source_file, raw.line),
                    });
                    continue;
                }
            };
            if !matched {
                continue;
            }

            // Matching a binding (even if explicitly excluded by an override) counts as classified
            membership.classified = true;
            if excluded {
                exclusions
                    .entry(&raw.id)
                    .or_default()
                    .extend(targets.iter().map(String::as_str));
                continue;
            }

            insert_class.execute(params![bc_id, raw.id])?;
            for t in targets {
                insert_member_with_ancestors(
                    &mut insert_member,
                    env,
                    t,
                    &raw.id,
                    &mut membership.types,
                )?;
            }
        }
    }

    // 3. Enforce `unclassified` policies
    let mut unclassified = Vec::new();
    for pol in &binder.unclassified_policies {
        if pol.policy == UnclassifiedPolicy::Allow {
            continue;
        }
        let producer = entity_source(&pol.source_type);
        let source = producer.map_or(pol.source_type.as_str(), |p| p.name.as_str());
        for (raw, membership) in raw_entities.iter().zip(&memberships) {
            if raw.fact_type == source
                && !membership.classified
                && producer.is_none_or(|p| {
                    p.extractor_id == raw.extractor_id
                        && p.manual == is_manual(&raw.extractor_id, &raw.scope_key)
                })
            {
                unclassified.push(UnclassifiedFinding {
                    source_type: raw.fact_type.clone(),
                    entity_id: raw.id.clone(),
                    policy: pol.policy,
                    source_file: raw.source_file.clone(),
                    line: raw.line,
                });
            }
        }
    }

    timing.mark("entities");

    // 4. Pre-resolve relation bindings (both cross-metamodel and raw-extractor -> metamodel, ADR-012)
    let mut implications: HashMap<String, Vec<RelationInfo>> = HashMap::new();
    let mut raw_targets: HashMap<(&str, bool, &str), Vec<RelationInfo>> = HashMap::new();
    for rb in &binder.relation_bindings {
        let resolve = |name: &str| {
            env.resolve_relation_by_qual(&QualIdent::new(
                name.split('.').map(String::from).collect(),
                rb.defined_in.clone(),
            ))
        };
        // Raw extractor sources have no metamodel declaration. Canonicalize declared
        // sources so chains work even when a binding uses the short Receiver.method form.
        let source = resolve(&rb.source_relation)
            .map(|info| info.canonical)
            .unwrap_or_else(|_| rb.source_relation.clone());
        for target in &rb.targets {
            let info = resolve(target).map_err(|e| RunnerError::Lowering(e.to_string()))?;
            if let Some(p) =
                project.and_then(|p| p.binding_sources.relations.get(&rb.source_relation))
            {
                raw_targets
                    .entry((&p.extractor_id, p.manual, &p.name))
                    .or_default()
                    .push(info);
            } else {
                implications.entry(source.clone()).or_default().push(info);
            }
        }
    }

    // Membership is final. Each raw relation has a fixed set of canonical
    // projections, including chained bindings. Validate the complete graph
    // before writing any edge or dispatching any rule.
    let declared: HashMap<_, _> = env
        .metamodels
        .values()
        .flat_map(|mm| &mm.relations)
        .map(|rel| (rel.canonical.as_str(), rel))
        .collect();
    let mut plan_ids = HashMap::new();
    let mut plans = Vec::new();
    let mut sources = Vec::with_capacity(raw_relations.len());
    let mut errors = RelationErrors::default();
    let mut unbound: BTreeMap<&str, (usize, &str, usize)> = BTreeMap::new();
    let types_by_id = |id: &str| {
        entity_index
            .get(id)
            .map(|&i| memberships[i].types.as_slice())
    };
    for rel in &raw_relations {
        // Fully qualified producer and model names need no receiver lookup.
        let source = if project.is_some()
            || implications.contains_key(&rel.name)
            || declared.contains_key(rel.name.as_str())
        {
            rel.name.as_str()
        } else {
            match resolve_raw_relation_name(
                env,
                &rel.name,
                &rel.from_id,
                types_by_id(&rel.from_id).unwrap_or_default(),
            ) {
                Ok(name) => name.unwrap_or(&rel.name),
                Err(err) => {
                    errors.add(rel, "ambiguous source", err.to_string());
                    &rel.name
                }
            }
        };
        // Raw targets are producer-specific. A second producer can emit the
        // same name without using this binding. The subsequent model
        // implications, in contrast, apply to every canonical model edge.
        let key = (
            rel.extractor_id.as_str(),
            is_manual(&rel.extractor_id, &rel.scope_key),
            source,
        );
        let index = *plan_ids.entry(key).or_insert_with(|| {
            let mut pending = vec![source];
            if let Some(targets) = raw_targets.get(&key) {
                pending.extend(targets.iter().map(|t| t.canonical.as_str()));
            }
            let mut reached = BTreeMap::new();
            while let Some(name) = pending.pop() {
                if let Some(info) = declared.get(name)
                    && reached.insert(name, *info).is_some()
                {
                    continue;
                }
                if let Some(targets) = implications.get(name) {
                    pending.extend(targets.iter().map(|t| t.canonical.as_str()));
                }
            }
            let index = plans.len();
            plans.push(reached.into_values().collect::<Vec<_>>());
            index
        });
        sources.push(index);
        let plan = &plans[index];
        if plan.is_empty() {
            unbound
                .entry(&rel.name)
                .and_modify(|e| e.0 += 1)
                .or_insert((1, &rel.source_file, rel.line));
        }
        if rel.to_ids.is_empty() {
            errors.add(
                rel,
                "empty target list",
                format!("from '{}' needs at least one destination", rel.from_id),
            );
        }
        // Every emitted id must resolve, even for unused relations. Only
        // relations projected into the model require model membership.
        let mut check = |id: &str, from: bool| {
            let role = if from { "from" } else { "to" };
            let types = types_by_id(id);
            let mut mismatches = Vec::new();
            for info in plan.iter() {
                // Binary relation arity is checked by the type checker.
                let expected = if from {
                    &info.receiver
                } else {
                    &info.params[0]
                };
                if types.is_none_or(|ts| ts.binary_search(&expected.as_str()).is_err()) {
                    mismatches.push((expected.as_str(), info.canonical.as_str()));
                }
            }
            let reason = if id.trim().is_empty() {
                "empty id"
            } else if types.is_none() {
                "missing"
            } else if !mismatches.is_empty() {
                if exclusions.get(id).is_some_and(|targets| {
                    targets.iter().any(|t| {
                        mismatches
                            .iter()
                            .any(|(expected, _)| env.is_subtype(t, expected))
                    })
                }) {
                    "excluded"
                } else {
                    "wrong type"
                }
            } else {
                return;
            };
            let actual = types.unwrap_or_default().join(", ");
            let actual = if actual.is_empty() {
                "no membership"
            } else {
                &actual
            };
            let requirement = if mismatches.is_empty() {
                "an existing entity".to_owned()
            } else {
                mismatches
                    .into_iter()
                    .map(|(ty, name)| format!("{ty} for {name}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            errors.add(
                rel,
                reason,
                format!("{role} '{id}' expected {requirement}, found {actual}"),
            );
        };
        check(&rel.from_id, true);
        for id in &rel.to_ids {
            check(id, false);
        }
    }
    errors.finish()?;
    timing.mark("resolve_relations");

    let mut projected_relations = 0;
    let mut insert_relation =
        tx.prepare("INSERT INTO mm_rels (canonical_rel, from_id, to_id) VALUES (?1, ?2, ?3)")?;
    for (rel, index) in raw_relations.iter().zip(sources) {
        for id in &rel.to_ids {
            for info in &plans[index] {
                insert_relation.execute(params![info.canonical, rel.from_id, id])?;
                projected_relations += 1;
            }
        }
    }

    drop(insert_relation);
    // No reads of mm_rels occur during assembly. Let SQLite sort each
    // index once instead of maintaining two B-trees for every inserted edge.
    // Both indexes must exist before the projection transaction commits.
    tx.execute_batch(&format!(
        r#"
        CREATE INDEX {schema}.idx_mm_rels_lookup ON mm_rels (canonical_rel, from_id, to_id);
        CREATE INDEX {schema}.idx_mm_rels_rev ON mm_rels (canonical_rel, to_id, from_id);
        "#
    ))?;

    let unbound_relations = unbound_relation_diagnostics(env, binder, unbound);

    timing.mark("write_relations");

    // Store attributes using the entity bindings' final types, and validate them:
    // strict presence & type checks grouped by `(root_type, field)` with bounded examples.
    let mut insert_attr = tx.prepare(
        "INSERT INTO mm_attrs (entity_id, attr_name, val_text, val_int, val_bool)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut enum_fields_cache: HashMap<Vec<&str>, EnumFields> = HashMap::new();
    let mut dq_groups: BTreeMap<(String, String), DataQualityGroup> = BTreeMap::new();
    for (raw, membership) in raw_entities.iter().zip(&memberships) {
        let sorted_types = &membership.types;
        let enum_fields = match enum_fields_cache.get(sorted_types) {
            Some(fields) => fields,
            None => enum_fields_cache
                .entry(sorted_types.clone())
                .or_insert_with_key(|types| enum_fields_of(env, types)),
        };
        for (attr_name, val) in canonicalize_enum_attrs(env, enum_fields, &raw.attrs).iter() {
            let (val_text, val_int, val_bool) = json_to_sql_cols(val);
            insert_attr.execute(params![raw.id, attr_name, val_text, val_int, val_bool])?;
        }
        let conflicts = enum_view_conflicts(env, sorted_types, enum_fields, &raw.attrs);
        let mut checked_fields: HashSet<(&str, &str)> = HashSet::new();
        for &canon_ty in sorted_types {
            let root_ty = env
                .root_entity
                .get(canon_ty)
                .map(String::as_str)
                .unwrap_or(canon_ty);
            let Some(declared_fields) = env.entity_fields.get(canon_ty) else {
                continue;
            };
            for (fname, finfo) in declared_fields {
                if !checked_fields.insert((root_ty, fname.as_str())) {
                    continue;
                }
                let sample = match raw.attrs.get(fname) {
                    None | Some(serde_json::Value::Null) if !finfo.optional => Some(format!(
                        "'{}' ({}:{}) missing required value",
                        raw.id, raw.source_file, raw.line
                    )),
                    Some(val) if !val.is_null() && !json_matches_ty(env, val, &finfo.ty) => {
                        Some(format!(
                            "'{}' ({}:{}) got {}",
                            raw.id, raw.source_file, raw.line, val
                        ))
                    }
                    Some(val) if conflicts.contains(fname) => Some(format!(
                        "'{}' ({}:{}) got {}, which another type of this entity reads differently \
                         (enum vs non-enum field); use the bare variant or rename one field",
                        raw.id, raw.source_file, raw.line, val
                    )),
                    _ => None,
                };
                if let Some(ex) = sample {
                    let entry = dq_groups
                        .entry((root_ty.to_string(), fname.clone()))
                        .or_insert_with(|| DataQualityGroup {
                            canonical_type: root_ty.to_string(),
                            field: fname.clone(),
                            expected_ty: finfo.ty.to_string(),
                            count: 0,
                            examples: Vec::new(),
                        });
                    entry.count += 1;
                    if entry.examples.len() < MAX_DQ_EXAMPLES {
                        entry.examples.push(ex);
                    }
                }
            }
        }
    }
    // Binder-filter evaluation failures, grouped by `(target root type, binding)`.
    for failure in &filter_errors {
        for target in &failure.targets {
            let root_ty = env
                .root_entity
                .get(target.as_str())
                .map(String::as_str)
                .unwrap_or(target.as_str());
            let entry = dq_groups
                .entry((
                    root_ty.to_string(),
                    format!("binder filter {}", failure.bc_id),
                ))
                .or_insert_with(|| DataQualityGroup {
                    canonical_type: root_ty.to_string(),
                    field: format!("binder filter {}", failure.bc_id),
                    expected_ty: "exact i64 arithmetic".to_string(),
                    count: 0,
                    examples: Vec::new(),
                });
            entry.count += 1;
            if entry.examples.len() < MAX_DQ_EXAMPLES {
                entry.examples.push(failure.example.clone());
            }
        }
    }
    let data_quality_errors: Vec<DataQualityGroup> = dq_groups.into_values().collect();

    timing.mark("attributes_and_validation");
    drop((insert_entity, insert_member, insert_class, insert_attr));
    tx.commit()?;
    timing.mark("commit");
    Ok(ProjectionResult {
        projected_entities: raw_entities.len(),
        projected_relations,
        unclassified,
        unbound_relations,
        data_quality_errors,
    })
}

/// Turns the dropped raw relation names into diagnostics and attaches a suggestion when the
/// same relation is spelled differently by a `bind relation` source or a declared relation.
fn unbound_relation_diagnostics(
    env: &TypeEnv,
    binder: &ResolvedBinder,
    unbound: BTreeMap<&str, (usize, &str, usize)>,
) -> Vec<UnboundRelation> {
    let known: BTreeSet<&str> = binder
        .relation_bindings
        .iter()
        .map(|rb| rb.source_relation.as_str())
        .chain(
            env.metamodels
                .values()
                .flat_map(|mm| &mm.relations)
                .map(|rel| rel.canonical.as_str()),
        )
        .collect();
    unbound
        .into_iter()
        .map(|(name, (facts, source_file, line))| {
            let spellings: Vec<&str> = known
                .iter()
                .copied()
                .filter(|cand| *cand != name && same_relation_other_spelling(name, cand))
                .take(3)
                .collect();
            UnboundRelation {
                relation: name.to_string(),
                facts,
                source_file: source_file.to_string(),
                line,
                suggestion: (!spellings.is_empty()).then(|| spellings.join(", ")),
            }
        })
        .collect()
}

/// Whether one dotted relation name is the other with leading segments dropped
/// (`has_container` / `Workload.has_container` / `k8s.Workload.has_container`).
fn same_relation_other_spelling(a: &str, b: &str) -> bool {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.split('.').collect(), b.split('.').collect());
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    long.ends_with(&short)
}

/// Group by raw relation and reason, retaining a bounded deterministic
/// selection of examples even when many edges point to the same missing id.
#[derive(Default)]
struct RelationErrors<'a> {
    groups: BTreeMap<(&'a str, &'static str), (usize, BTreeSet<String>)>,
}

impl<'a> RelationErrors<'a> {
    fn add(&mut self, rel: &'a RawRelation, reason: &'static str, detail: String) {
        let (count, examples) = self.groups.entry((&rel.name, reason)).or_default();
        *count += 1;
        examples.insert(format!(
            "{} {}:{} {detail}",
            rel.extractor_id, rel.source_file, rel.line
        ));
        if examples.len() > MAX_DQ_EXAMPLES {
            examples.pop_last();
        }
    }

    fn finish(self) -> Result<()> {
        if self.groups.is_empty() {
            return Ok(());
        }
        let mut message = "invalid relation endpoints".to_owned();
        for ((name, reason), (count, examples)) in self.groups {
            use std::fmt::Write;
            let _ = write!(message, "\n  {name}: {count} {reason}");
            for example in examples {
                let _ = write!(message, "\n    {example}");
            }
        }
        Err(RunnerError::DataQuality(message))
    }
}

fn insert_member_with_ancestors<'a>(
    insert_member: &mut rusqlite::Statement<'_>,
    env: &'a TypeEnv,
    canonical_ty: &'a str,
    entity_id: &str,
    types: &mut Vec<&'a str>,
) -> Result<()> {
    let mut cur = Some(canonical_ty);
    while let Some(ty) = cur {
        // Memberships are usually a root and a few subsets. Keep borrowed
        // names sorted once for endpoint checks, diagnostics and enum views.
        let Err(position) = types.binary_search(&ty) else {
            // An earlier insertion already recorded this type and every ancestor.
            break;
        };
        types.insert(position, ty);
        insert_member.execute(params![ty, entity_id])?;
        cur = env.subset_parent.get(ty).map(String::as_str);
    }
    Ok(())
}

fn resolve_raw_relation_name<'a>(
    env: &'a TypeEnv,
    raw_name: &str,
    from_id: &str,
    from_tys: &[&str],
) -> Result<Option<&'a str>> {
    let mut candidates = Vec::new();
    for rel in env.metamodels.values().flat_map(|mm| &mm.relations) {
        if rel.canonical == raw_name {
            return Ok(Some(&rel.canonical));
        }
        // Receiver membership disambiguates short names. An incompatible
        // receiver must still be diagnosed for a uniquely named relation.
        if rel.matches_name(raw_name) {
            let compatible = from_tys.binary_search(&rel.receiver.as_str()).is_ok();
            candidates.push((rel.canonical.as_str(), compatible));
        }
    }
    if candidates.len() > 1 && candidates.iter().any(|(_, compatible)| *compatible) {
        candidates.retain(|(_, compatible)| *compatible);
    }
    if candidates.len() > 1 {
        return Err(RunnerError::DataQuality(format!(
            "ambiguous relation '{raw_name}' on '{from_id}'; qualify as Metamodel.Receiver.relation"
        )));
    }
    Ok(candidates.first().map(|(name, _)| *name))
}

/// Enum-typed fields of an entity: field name -> the enums the field is declared with in the
/// types the entity may belong to.
type EnumFields = BTreeMap<String, Vec<String>>;

fn enum_fields_of(env: &TypeEnv, types: &[impl AsRef<str>]) -> EnumFields {
    let mut out: EnumFields = BTreeMap::new();
    let mut non_enum: BTreeSet<String> = BTreeSet::new();
    for ty in types {
        let Some(fields) = env.entity_fields.get(ty.as_ref()) else {
            continue;
        };
        for (name, info) in fields {
            if let Ty::Enum(canon) = &info.ty {
                let enums = out.entry(name.clone()).or_default();
                if !enums.contains(canon) {
                    enums.push(canon.clone());
                }
            } else {
                non_enum.insert(name.clone());
            }
        }
    }
    // A field that one of the entity's types declares with a non-enum type (e.g. `String`) keeps
    // its raw value: rewriting it would change what that type's rules see. If that leaves the enum
    // type with a non-canonical value, `enum_view_conflicts` reports it.
    out.retain(|name, _| !non_enum.contains(name));
    out
}

/// Fields whose value cannot serve every type of the entity: one type declares an enum, another a
/// non-enum type (so the field is not in `enum_fields` and keeps its raw text), and the value is
/// a spelling the enum type would have rewritten. An attribute is stored once per entity, so
/// keeping either form would silently change the result of the other type's rules.
fn enum_view_conflicts(
    env: &TypeEnv,
    types: &[&str],
    enum_fields: &EnumFields,
    attrs: &BTreeMap<String, serde_json::Value>,
) -> BTreeSet<String> {
    types
        .iter()
        .filter_map(|&ty| env.entity_fields.get(ty))
        .flatten()
        .filter(|(name, info)| {
            let Ty::Enum(canon) = &info.ty else {
                return false;
            };
            !enum_fields.contains_key(name.as_str())
                && attrs
                    .get(name.as_str())
                    .and_then(|v| v.as_str())
                    .is_some_and(|raw| {
                        env.canonical_enum_variant(canon, raw)
                            .is_some_and(|variant| variant != raw)
                    })
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Rewrites the enum-typed attributes of `attrs` to their canonical spelling
/// ([`TypeEnv::canonical_enum_variant`]: the bare variant), so `Active`, `Status.Active` and
/// `M.Status.Active` become one value. A value that is not a valid spelling of any of the
/// field's enums is left untouched, so it still surfaces as a data-quality error.
fn canonicalize_enum_attrs<'a>(
    env: &TypeEnv,
    enum_fields: &EnumFields,
    attrs: &'a BTreeMap<String, serde_json::Value>,
) -> Cow<'a, BTreeMap<String, serde_json::Value>> {
    let mut result = Cow::Borrowed(attrs);
    for (name, enums) in enum_fields {
        let Some(raw) = attrs.get(name).and_then(serde_json::Value::as_str) else {
            continue;
        };
        if let Some(variant) = enums
            .iter()
            .find_map(|e| env.canonical_enum_variant(e, raw))
            && raw != variant
        {
            result
                .to_mut()
                .insert(name.clone(), serde_json::Value::String(variant.to_string()));
        }
    }
    result
}

/// Canonicalizes the enum-typed attributes of an entity of the given canonical `types` (see
/// [`canonicalize_enum_attrs`]); the form in which projection stores facts and in which
/// [`eval_attr_filter`] expects them.
pub fn canonicalize_entity_enum_attrs(
    env: &TypeEnv,
    types: &[String],
    attrs: &BTreeMap<String, serde_json::Value>,
) -> BTreeMap<String, serde_json::Value> {
    canonicalize_enum_attrs(env, &enum_fields_of(env, types), attrs).into_owned()
}

fn json_to_sql_cols(val: &serde_json::Value) -> (Option<String>, Option<i64>, Option<i64>) {
    match val {
        serde_json::Value::Null => (None, None, None),
        serde_json::Value::String(s) => (Some(s.clone()), None, None),
        serde_json::Value::Number(n) => (Some(n.to_string()), n.as_i64(), None),
        serde_json::Value::Bool(b) => (
            Some(if *b { "true" } else { "false" }.to_string()),
            None,
            Some(if *b { 1 } else { 0 }),
        ),
        other => (Some(other.to_string()), None, None),
    }
}

fn json_matches_ty(env: &TypeEnv, val: &serde_json::Value, expected: &Ty) -> bool {
    match expected {
        Ty::Prim(PrimType::String) => val.is_string(),
        Ty::Prim(PrimType::Int) => val.as_i64().is_some(),
        Ty::Prim(PrimType::Bool) => val.is_boolean(),
        Ty::Enum(canon_enum) => val
            .as_str()
            .is_some_and(|s| env.canonical_enum_variant(canon_enum, s).is_some()),
        _ => false,
    }
}

/// A binder filter that cannot be decided for one entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterError {
    /// Exact `i64` arithmetic in the filter (`+`, `-`, scalar `*`) overflowed; `expr` is the
    /// offending sub-expression. The filter has no truth value for this entity.
    IntegerOverflow { expr: String },
}

impl std::fmt::Display for FilterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FilterError::IntegerOverflow { expr } => write!(
                f,
                "integer overflow evaluating binder filter arithmetic `{expr}`: the exact result does not fit i64"
            ),
        }
    }
}

impl std::error::Error for FilterError {}

/// One entity whose binder filter could not be decided (see [`FilterError`]).
struct FilterEvalFailure {
    bc_id: String,
    /// Canonical target types of the binding (the binding's source type if none resolved).
    targets: Vec<String>,
    example: String,
}

/// `(matched, excluded)` of one raw entity against one binding: `matched` is the `where` filter
/// (true when absent), `excluded` is any `override ... exclude where` (only evaluated when matched).
/// The filters were validated ([`validate_attr_filter`]) before the entity loop and `attrs` are
/// already in the canonical enum spelling.
fn binding_decision(
    env: &TypeEnv,
    binding: &siv_ir::ir::ResolvedBinding,
    attrs: &BTreeMap<String, serde_json::Value>,
) -> std::result::Result<(bool, bool), FilterError> {
    if let Some(f) = &binding.filter
        && !eval_filter(env, f, attrs)?
    {
        return Ok((false, false));
    }
    for ex in &binding.exclusions {
        if eval_filter(env, &ex.exclude_where, attrs)? {
            return Ok((true, true));
        }
    }
    Ok((true, false))
}

/// Evaluates a binder / exception `where` filter (`schema == "public"`, `name in ["a", "b"]`,
/// `has(x.f) == false`, ...) over a raw extracted entity's attributes, resolving enum literals
/// strictly against `TypeEnv`.
///
/// `attrs` must already use the canonical enum spelling for enum-typed fields
/// ([`canonicalize_enum_attrs`]; projection does this), because the evaluator has no field types.
///
/// The filter must stay inside the filter language ([`siv_lang::filter_shape_errors`]; the type
/// checker enforces it at compile time). A filter that does not is an error here, never a silent
/// `false`.
///
/// Return [`RunnerError::Filter`] ([`FilterError::IntegerOverflow`]) only
/// when checked arithmetic leaves the filter undecided for this entity.
pub fn eval_attr_filter(
    env: &TypeEnv,
    expr: &Expr,
    attrs: &BTreeMap<String, serde_json::Value>,
) -> Result<bool> {
    validate_attr_filter(expr)?;
    Ok(eval_filter(env, expr, attrs)?)
}

/// Checks that `expr` only uses constructs the filter evaluator implements.
pub fn validate_attr_filter(expr: &Expr) -> Result<()> {
    match siv_lang::filter_shape_errors(expr).into_iter().next() {
        None => Ok(()),
        Some(e) => Err(RunnerError::UnsupportedFilter(e.to_string())),
    }
}

/// Whether `expr` is a boolean formula (as opposed to an attribute, a literal or arithmetic).
fn is_bool_formula(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Or(..)
            | ExprKind::And(..)
            | ExprKind::Not(_)
            | ExprKind::Has { .. }
            | ExprKind::Call { .. }
            | ExprKind::CmpChain { .. }
    )
}

/// Evaluates an expression already accepted by [`validate_attr_filter`].
fn eval_filter(
    env: &TypeEnv,
    expr: &Expr,
    attrs: &BTreeMap<String, serde_json::Value>,
) -> std::result::Result<bool, FilterError> {
    Ok(match &expr.kind {
        ExprKind::Or(a, b) | ExprKind::And(a, b) => {
            let decisive = matches!(expr.kind, ExprKind::Or(..));
            return match eval_filter(env, a, attrs) {
                Ok(v) if v == decisive => Ok(v),
                Ok(_) => eval_filter(env, b, attrs),
                Err(err) => match eval_filter(env, b, attrs) {
                    Ok(v) if v == decisive => Ok(v),
                    _ => Err(err),
                },
            };
        }
        ExprKind::Not(a) => !eval_filter(env, a, attrs)?,
        ExprKind::Literal(Literal::Bool(b)) => *b,
        ExprKind::Call { .. } => {
            let (op, field, pattern) = siv_lang::text_filter(expr).expect("validated text filter");
            attrs
                .get(field)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|value| op.matches_text(value, pattern))
        }
        ExprKind::Has { field, .. } => attrs.get(field).is_some_and(|v| !v.is_null()),
        ExprKind::CmpChain { first, rest } => {
            // A comparison chain is a conjunction of adjacent links.
            // Preserve undecided links until a false link settles the chain.
            let mut pending = None;
            let mut eval = |term: &Expr| match eval_attr_val(env, term, attrs) {
                Ok(value) => Some(value),
                Err(err) => {
                    pending.get_or_insert(err);
                    None
                }
            };
            let mut last_expr = first.as_ref();
            let mut last = eval(first);
            for (op, rhs) in rest {
                let prev_expr = last_expr;
                let left = last;
                last_expr = rhs;
                last = eval(rhs);
                let bool_link = matches!(op, CmpOp::Eq | CmpOp::Ne)
                    && (is_bool_formula(prev_expr) || is_bool_formula(rhs));
                // Missing operands settle ordinary comparisons even when
                // the other side is still undecided.
                if !bool_link && (matches!(left, Some(None)) || matches!(last, Some(None))) {
                    return Ok(false);
                }
                let (Some(prev), Some(rv)) = (left, last.as_ref()) else {
                    continue;
                };
                // `==` / `!=` with a boolean formula on either side compares two Bool values, and
                // an absent Bool attribute is `false` there (as in rules: `b` is `b == true`, and
                // comparisons over an absent attribute are false), so `has(x) == b` is total.
                // The coercion is local to this link: the next link sees `rhs`'s own value, as in
                // the pairwise expansion `a == b and b == c`.
                let (l, r) = if bool_link {
                    (
                        prev.clone().or(Some(AttrVal::Bool(false))),
                        rv.clone().or(Some(AttrVal::Bool(false))),
                    )
                } else {
                    (prev.clone(), rv.clone())
                };
                let ok = match op {
                    CmpOp::Eq => attr_vals_eq(&l, &r),
                    CmpOp::Ne => l.is_some() && r.is_some() && !attr_vals_eq(&l, &r),
                    CmpOp::Lt => attr_cmp_int(&l, &r, |a, b| a < b),
                    CmpOp::Le => attr_cmp_int(&l, &r, |a, b| a <= b),
                    CmpOp::Gt => attr_cmp_int(&l, &r, |a, b| a > b),
                    CmpOp::Ge => attr_cmp_int(&l, &r, |a, b| a >= b),
                    CmpOp::In => match (&l, &r) {
                        (Some(p), Some(AttrVal::List(items))) => items
                            .iter()
                            .any(|it| attr_vals_eq(&Some(p.clone()), &Some(it.clone()))),
                        _ => false,
                    },
                };
                if !ok {
                    return Ok(false);
                }
            }
            if let Some(err) = pending {
                return Err(err);
            }
            true
        }
        other => unreachable!(
            "binder filter construct {other:?} passed validation but has no evaluator; \
             `siv_lang::filter_shape_errors` and `eval_filter` are out of sync"
        ),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AttrVal {
    Str(String),
    /// Resolved against `TypeEnv::enums`: list of matching canonical enum names + variant.
    Enum {
        canon_enums: Vec<String>,
        variant: String,
    },
    Int(i64),
    Bool(bool),
    List(Vec<AttrVal>),
}

fn resolve_enum_candidates(env: &TypeEnv, qi: &QualIdent) -> Option<AttrVal> {
    if qi.parts.len() < 2 || qi.parts.len() > 3 {
        return None;
    }
    let variant = qi.last();
    if let Ok(canon) = env.resolve_enum_variant(&[], qi) {
        return Some(AttrVal::Enum {
            canon_enums: vec![canon],
            variant: variant.to_string(),
        });
    }
    if qi.parts.len() == 2 {
        let enum_short = &qi.parts[0];
        let mut cands: Vec<String> = env
            .metamodels
            .values()
            .filter_map(|mm| {
                let ei = mm.enums.get(enum_short)?;
                if ei.variants.contains(variant) {
                    Some(ei.canonical.clone())
                } else {
                    None
                }
            })
            .collect();
        cands.sort();
        if !cands.is_empty() {
            return Some(AttrVal::Enum {
                canon_enums: cands,
                variant: variant.to_string(),
            });
        }
    }
    None
}

fn eval_attr_val(
    env: &TypeEnv,
    expr: &Expr,
    attrs: &BTreeMap<String, serde_json::Value>,
) -> std::result::Result<Option<AttrVal>, FilterError> {
    Ok(match &expr.kind {
        ExprKind::Var(name) => attrs.get(name).and_then(json_to_attr_val),
        ExprKind::FieldAccess { target, field } => {
            let qi = QualIdent::new(vec![target.clone(), field.clone()], expr.span.clone());
            if let Some(ev) = resolve_enum_candidates(env, &qi) {
                Some(ev)
            } else {
                attrs.get(field).and_then(json_to_attr_val)
            }
        }
        ExprKind::Literal(lit) => lit_to_attr_val(env, lit),
        ExprKind::List(lits) => {
            let items: Option<Vec<AttrVal>> =
                lits.iter().map(|l| lit_to_attr_val(env, l)).collect();
            items.map(AttrVal::List)
        }
        ExprKind::Arith { op, left, right } => {
            let left = eval_attr_val(env, left, attrs);
            let right = eval_attr_val(env, right, attrs);
            if matches!(left, Ok(None)) || matches!(right, Ok(None)) {
                return Ok(None);
            }
            let (Some(AttrVal::Int(a)), Some(AttrVal::Int(b))) = (left?, right?) else {
                return Ok(None);
            };
            let exact = match op {
                ArithOp::Add => a.checked_add(b),
                ArithOp::Sub => a.checked_sub(b),
            };
            Some(AttrVal::Int(exact.ok_or_else(|| {
                FilterError::IntegerOverflow {
                    expr: expr.to_string(),
                }
            })?))
        }
        ExprKind::Scale { coeff, expr: inner } => {
            let Some(AttrVal::Int(a)) = eval_attr_val(env, inner, attrs)? else {
                return Ok(None);
            };
            Some(AttrVal::Int(coeff.checked_mul(a).ok_or_else(|| {
                FilterError::IntegerOverflow {
                    expr: expr.to_string(),
                }
            })?))
        }
        // Boolean formulas are values too (`has(x.f) == false`, `(a > 1) == (b > 1)`).
        ExprKind::Or(..)
        | ExprKind::And(..)
        | ExprKind::Not(_)
        | ExprKind::Has { .. }
        | ExprKind::Call { .. }
        | ExprKind::CmpChain { .. } => Some(AttrVal::Bool(eval_filter(env, expr, attrs)?)),
        other => unreachable!(
            "binder filter operand {other:?} passed validation but has no evaluator; \
             `siv_lang::filter_shape_errors` and `eval_attr_val` are out of sync"
        ),
    })
}

fn json_to_attr_val(v: &serde_json::Value) -> Option<AttrVal> {
    match v {
        serde_json::Value::String(s) => Some(AttrVal::Str(s.clone())),
        serde_json::Value::Number(n) => n.as_i64().map(AttrVal::Int),
        serde_json::Value::Bool(b) => Some(AttrVal::Bool(*b)),
        _ => None,
    }
}

fn lit_to_attr_val(env: &TypeEnv, l: &Literal) -> Option<AttrVal> {
    match l {
        Literal::String(s) => Some(AttrVal::Str(s.clone())),
        Literal::Int(n) => Some(AttrVal::Int(*n)),
        Literal::Bool(b) => Some(AttrVal::Bool(*b)),
        Literal::EnumRef(qi) => resolve_enum_candidates(env, qi),
    }
}

fn enum_matches_str(canon_enums: &[String], variant: &str, s: &str) -> bool {
    if s == variant {
        return true;
    }
    if let Some((prefix, v)) = s.rsplit_once('.')
        && v == variant
    {
        return canon_enums.iter().any(|ce| {
            let short_enum = ce.rsplit('.').next().unwrap_or(ce.as_str());
            prefix == short_enum || prefix == ce
        });
    }
    false
}

fn attr_vals_eq(a: &Option<AttrVal>, b: &Option<AttrVal>) -> bool {
    match (a, b) {
        (Some(AttrVal::Str(x)), Some(AttrVal::Str(y))) => x == y,
        (
            Some(AttrVal::Str(s)),
            Some(AttrVal::Enum {
                canon_enums,
                variant,
            }),
        )
        | (
            Some(AttrVal::Enum {
                canon_enums,
                variant,
            }),
            Some(AttrVal::Str(s)),
        ) => enum_matches_str(canon_enums, variant, s),
        (
            Some(AttrVal::Enum {
                canon_enums: c1,
                variant: v1,
            }),
            Some(AttrVal::Enum {
                canon_enums: c2,
                variant: v2,
            }),
        ) => v1 == v2 && c1.iter().any(|e| c2.contains(e)),
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

fn attr_cmp_int(a: &Option<AttrVal>, b: &Option<AttrVal>, f: impl Fn(i64, i64) -> bool) -> bool {
    matches!((a, b), (Some(AttrVal::Int(x)), Some(AttrVal::Int(y))) if f(*x, *y))
}

#[allow(dead_code)]
fn _keep_raw_entity_ref(_: &RawEntity) {}

#[cfg(test)]
mod filter_arith_tests {
    use super::*;
    use siv_ir::ast::{BinderItem, Declaration};

    fn env() -> TypeEnv {
        let src = "metamodel M { entity T { f?: Int g?: Int } }";
        let file = siv_lang::parse_file("m.siv", src).unwrap();
        siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap()
    }

    fn filter(src: &str) -> Expr {
        let text = format!("binder b {{ bind x.E where {src} as M.T }}");
        let file = siv_lang::parse_file("b.siv", &text).unwrap();
        let Declaration::Binder(b) = &file.declarations[0] else {
            unreachable!()
        };
        let BinderItem::Bind(bi) = &b.items[0] else {
            unreachable!()
        };
        bi.filter.clone().unwrap()
    }

    fn eval(src: &str, f: Option<i64>, g: Option<i64>) -> std::result::Result<bool, FilterError> {
        let mut attrs = BTreeMap::new();
        if let Some(f) = f {
            attrs.insert("f".to_string(), serde_json::json!(f));
        }
        if let Some(g) = g {
            attrs.insert("g".to_string(), serde_json::json!(g));
        }
        let f = filter(src);
        validate_attr_filter(&f).unwrap();
        eval_filter(&env(), &f, &attrs)
    }

    fn overflows(r: std::result::Result<bool, FilterError>) -> bool {
        matches!(r, Err(FilterError::IntegerOverflow { .. }))
    }

    #[test]
    fn exactly_at_the_bounds_still_evaluates() {
        assert_eq!(eval("f + 1 - 1 == f", Some(i64::MAX - 1), None), Ok(true));
        assert_eq!(eval("f - 1 + 1 == f", Some(i64::MIN + 1), None), Ok(true));
        assert_eq!(
            eval("f + g == 9223372036854775807", Some(i64::MAX - 1), Some(1)),
            Ok(true)
        );
        assert_eq!(
            eval(
                "f - g == -9223372036854775807",
                Some(-1),
                Some(i64::MAX - 1)
            ),
            Ok(true)
        );
        assert_eq!(
            eval("2 * f == 9223372036854775806", Some(i64::MAX / 2), None),
            Ok(true)
        );
        assert_eq!(
            eval("-1 * f == 9223372036854775807", Some(i64::MIN + 1), None),
            Ok(true)
        );
        assert_eq!(eval("-1 * f < 0", Some(i64::MAX), None), Ok(true));
    }

    #[test]
    fn overflow_is_an_error_never_a_panic_or_a_wrap() {
        assert!(overflows(eval("f + 1 > 0", Some(i64::MAX), None)));
        assert!(overflows(eval("f + g > 0", Some(i64::MAX), Some(1))));
        assert!(overflows(eval("f - 2 < 0", Some(i64::MIN + 1), None)));
        assert!(overflows(eval("f - g < 0", Some(i64::MIN + 1), Some(2))));
        assert!(overflows(eval("2 * f > 0", Some(i64::MAX), None)));
        assert!(overflows(eval("-2 * f > 0", Some(i64::MIN / 2), None)));
        // A wrap would have made this round trip compare equal.
        assert!(overflows(eval("f + 1 - 1 == f", Some(i64::MAX), None)));
        // The error propagates through `not`, `and`, `or` and comparison chains.
        assert!(overflows(eval("not (f + 1 > 0)", Some(i64::MAX), None)));
        assert!(overflows(eval(
            "g == 1 and f + 1 > 0",
            Some(i64::MAX),
            Some(1)
        )));
        assert!(overflows(eval(
            "g == 2 or f + 1 > 0",
            Some(i64::MAX),
            Some(1)
        )));
    }

    #[test]
    fn absent_operands_and_untaken_branches_are_not_overflows() {
        assert_eq!(eval("f + 1 > 0", None, None), Ok(false));
        assert_eq!(eval("f + g > 0", Some(i64::MAX), None), Ok(false));
        assert_eq!(
            eval("g == 2 and f + 1 > 0", Some(i64::MAX), Some(1)),
            Ok(false)
        );
    }

    #[test]
    fn error_message_names_the_arithmetic() {
        let err = eval("f + 1 > 0", Some(i64::MAX), None).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("integer overflow") && msg.contains("f + 1"),
            "{msg}"
        );
    }
}
