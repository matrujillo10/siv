use crate::error::{Result, RunnerError};
use rusqlite::params;
use siv_ir::ast::{
    ArithOp, CmpOp, Expr, ExprKind, Literal, PrimType, QualIdent, UnclassifiedPolicy,
};
use siv_ir::ir::ResolvedBinder;
use siv_ir::verdict::{
    BackendVerdict, DanglingEndpoint, DataQualityGroup, ErrorDetail, ErrorKind, L2Tier, Regime,
    UnboundRelation, UnclassifiedFinding, VerdictStatus,
};
use siv_lang::TypeEnv;
use siv_lang::typecheck::Ty;
use siv_store::{FactStore, RawEntity};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Maximum number of individual entity examples retained per `(canonical_type, field)` data-quality group.
pub const MAX_DQ_EXAMPLES: usize = 5;

#[derive(Debug, Clone, Default)]
pub struct ProjectionResult {
    pub projected_entities: usize,
    pub projected_relations: usize,
    pub unclassified: Vec<UnclassifiedFinding>,
    pub dangling_endpoints: Vec<DanglingEndpoint>,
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
        CREATE INDEX {schema}.idx_mm_rels_lookup ON mm_rels (canonical_rel, from_id, to_id);
        CREATE INDEX {schema}.idx_mm_rels_rev ON mm_rels (canonical_rel, to_id, from_id);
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
    let mut seen_entity_owner: HashMap<&str, (&str, &str)> =
        HashMap::with_capacity(raw_entities.len());
    for raw in &raw_entities {
        if let Some((prev_ext, prev_ty)) = seen_entity_owner.get(raw.id.as_str())
            && *prev_ext != raw.extractor_id.as_str()
        {
            return Err(RunnerError::EntityIdCollision(format!(
                "entity ID '{}' was emitted by both extractor '{}' ({}) and extractor '{}' ({}); prefix entity IDs with a unique namespace per extractor",
                raw.id, prev_ext, prev_ty, raw.extractor_id, raw.fact_type
            )));
        }
        seen_entity_owner.insert(
            raw.id.as_str(),
            (raw.extractor_id.as_str(), raw.fact_type.as_str()),
        );
    }

    // Map `entity_id -> set of canonical types` for relation resolution
    let mut entity_types: HashMap<String, HashSet<String>> = HashMap::new();
    let mut classified_ids: HashSet<&str> = HashSet::new();
    // Entities / `(entity_id, target_canonical_type)` explicitly excluded by `override ... exclude where`.
    let mut excluded_entities: HashSet<String> = HashSet::new();
    let mut excluded_targets: HashSet<(String, String)> = HashSet::new();

    let tx = conn.transaction()?;
    let mut projected_entities = 0usize;
    let mut filter_errors: Vec<FilterEvalFailure> = Vec::new();

    let mut insert_entity =
        tx.prepare("INSERT INTO mm_entities (id, source_file, line) VALUES (?1, ?2, ?3)")?;
    let mut insert_member =
        tx.prepare("INSERT OR IGNORE INTO mm_members (canonical_type, entity_id) VALUES (?1, ?2)")?;
    let mut insert_class =
        tx.prepare("INSERT OR IGNORE INTO mm_bound_classes (bc_id, entity_id) VALUES (?1, ?2)")?;
    for raw in &raw_entities {
        insert_entity.execute(params![raw.id, raw.source_file, raw.line as i64])?;
        projected_entities += 1;

        // 1. Direct canonical or unambiguous short entity/subset name.
        if let Some(Some(canon)) = direct_types.get(raw.fact_type.as_str()) {
            insert_member_with_ancestors(
                &mut insert_member,
                env,
                canon,
                &raw.id,
                &mut entity_types,
            )?;
            classified_ids.insert(&raw.id);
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
                    classified_ids.insert(&raw.id);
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
            classified_ids.insert(&raw.id);
            if excluded {
                excluded_entities.insert(raw.id.clone());
                for t in targets {
                    excluded_targets.insert((raw.id.clone(), t.clone()));
                }
                continue;
            }

            insert_class.execute(params![bc_id, raw.id])?;
            for t in targets {
                insert_member_with_ancestors(
                    &mut insert_member,
                    env,
                    t,
                    &raw.id,
                    &mut entity_types,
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
        for raw in &raw_entities {
            if raw.fact_type == source
                && !classified_ids.contains(raw.id.as_str())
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

    // Snapshot explicit memberships for excluded entities only (O(|excluded_entities|)) so a
    // legitimate non-excluded binding for the same entity still stands while `bind relation`
    // never resurrects excluded entities or excluded targets.
    let mut explicitly_bound_entities: HashSet<String> = HashSet::new();
    let mut explicitly_bound_targets: HashSet<(String, String)> = HashSet::new();
    for id in &excluded_entities {
        if let Some(tys) = entity_types.get(id) {
            explicitly_bound_entities.insert(id.clone());
            for ty in tys {
                explicitly_bound_targets.insert((id.clone(), ty.clone()));
            }
        }
    }

    timing.mark("entities");

    // 4. Pre-resolve relation bindings (both cross-metamodel and raw-extractor -> metamodel, ADR-012)
    let mut implications: HashMap<String, Vec<siv_lang::typecheck::RelationInfo>> = HashMap::new();
    let mut raw_targets: HashMap<(&str, bool, &str), Vec<siv_lang::typecheck::RelationInfo>> =
        HashMap::new();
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

    let raw_binding = |i: usize| {
        let r = &raw_relations[i];
        raw_targets.get(&(
            r.extractor_id.as_str(),
            is_manual(&r.extractor_id, &r.scope_key),
            r.name.as_str(),
        ))
    };

    // Pre-index declared relations by canonical name so Pass 5 enforces per-edge typing and
    // implication closure matching the solver's `bind relation` axiom (`smt.rs`):
    // `(u ∈ Recv(S) ∧ v ∈ Param(S) ∧ S(u, v)) => (u ∈ Recv(T) ∧ v ∈ Param(T) ∧ T(u, v))`.
    let declared_relations: HashMap<&str, &siv_lang::typecheck::RelationInfo> = env
        .metamodels
        .values()
        .flat_map(|mm| &mm.relations)
        .map(|rel| (rel.canonical.as_str(), rel))
        .collect();

    // 5a. Per-edge relation binding closure:
    //   - Raw-extractor sources (names not declared in any metamodel) project each `(from, to)`
    //     edge into their bound targets atomically: both endpoints must be allowed by
    //     `should_insert_rel_member` before either endpoint is promoted or the edge is emitted.
    //   - Declared metamodel sources enter the closure for an edge `(from, to)` only once both
    //     endpoints belong to the source relation's declared receiver and parameter types, and
    //     cross-metamodel implications iterate to a fixpoint so the outcome is order-independent.
    //   - Visited sets stay local per `(raw_relation, to_id)` edge so cycles and diamonds
    //     terminate while distinct raw facts preserve their edge counts.
    struct EdgeState<'a> {
        rel_idx: usize,
        to_id: &'a str,
        emitted: BTreeSet<&'a str>,
        pending: Vec<&'a str>,
    }

    let mut edges: Vec<EdgeState<'_>> = Vec::new();
    let mut rel_edge_ranges: Vec<std::ops::Range<usize>> = Vec::with_capacity(raw_relations.len());
    for (rel_idx, rel) in raw_relations.iter().enumerate() {
        let start = edges.len();
        for to_id in &rel.to_ids {
            edges.push(EdgeState {
                rel_idx,
                to_id: to_id.as_str(),
                emitted: BTreeSet::new(),
                pending: Vec::new(),
            });
        }
        rel_edge_ranges.push(start..edges.len());
    }

    // Seed raw-extractor relation bindings (source is not a declared metamodel relation).
    for (rel_idx, rel) in raw_relations.iter().enumerate() {
        let targets = raw_binding(rel_idx).or_else(|| {
            if declared_relations.contains_key(rel.name.as_str()) {
                None
            } else {
                implications.get(rel.name.as_str())
            }
        });
        let Some(targets) = targets else {
            continue;
        };
        for edge in &mut edges[rel_edge_ranges[rel_idx].clone()] {
            for target in targets {
                if edge.emitted.contains(target.canonical.as_str()) {
                    continue;
                }
                let from_ok = should_insert_rel_member(
                    env,
                    &seen_entity_owner,
                    &excluded_entities,
                    &excluded_targets,
                    &explicitly_bound_entities,
                    &explicitly_bound_targets,
                    &rel.from_id,
                    &target.receiver,
                );
                let to_ok = target.params.first().is_none_or(|param| {
                    should_insert_rel_member(
                        env,
                        &seen_entity_owner,
                        &excluded_entities,
                        &excluded_targets,
                        &explicitly_bound_entities,
                        &explicitly_bound_targets,
                        edge.to_id,
                        param,
                    )
                });
                if !from_ok || !to_ok {
                    continue;
                }
                insert_member_with_ancestors(
                    &mut insert_member,
                    env,
                    &target.receiver,
                    &rel.from_id,
                    &mut entity_types,
                )?;
                if let Some(param) = target.params.first() {
                    insert_member_with_ancestors(
                        &mut insert_member,
                        env,
                        param,
                        edge.to_id,
                        &mut entity_types,
                    )?;
                }
                edge.emitted.insert(target.canonical.as_str());
                edge.pending.push(target.canonical.as_str());
            }
        }
    }

    // Fixpoint: resolve declared metamodel relation sources and propagate cross-metamodel
    // `bind relation` implications per edge once both endpoints of the source relation hold.
    let mut declared_matched: Vec<Option<&str>> = vec![None; raw_relations.len()];
    let mut changed = true;
    while changed {
        changed = false;
        for (rel_idx, rel) in raw_relations.iter().enumerate() {
            if declared_matched[rel_idx].is_none() {
                declared_matched[rel_idx] =
                    resolve_raw_relation_name(env, &rel.name, &rel.from_id, &entity_types)?;
            }
            if let Some(canon) = declared_matched[rel_idx] {
                let info = declared_relations.get(canon).copied();
                let from_typed = info.is_none_or(|i| {
                    entity_types
                        .get(&rel.from_id)
                        .is_some_and(|tys| tys.contains(&i.receiver))
                });
                if from_typed {
                    let param_ty = info.and_then(|i| i.params.first());
                    for edge in &mut edges[rel_edge_ranges[rel_idx].clone()] {
                        let to_typed = param_ty.is_none_or(|param| {
                            entity_types
                                .get(edge.to_id)
                                .is_some_and(|tys| tys.contains(param))
                        });
                        if to_typed && edge.emitted.insert(canon) {
                            edge.pending.push(canon);
                            changed = true;
                        }
                    }
                }
            }

            for edge in &mut edges[rel_edge_ranges[rel_idx].clone()] {
                while let Some(source_canon) = edge.pending.pop() {
                    let Some(targets) = implications.get(source_canon) else {
                        continue;
                    };
                    for target in targets {
                        if edge.emitted.contains(target.canonical.as_str()) {
                            continue;
                        }
                        let from_ok = should_insert_rel_member(
                            env,
                            &seen_entity_owner,
                            &excluded_entities,
                            &excluded_targets,
                            &explicitly_bound_entities,
                            &explicitly_bound_targets,
                            &rel.from_id,
                            &target.receiver,
                        );
                        let to_ok = target.params.first().is_none_or(|param| {
                            should_insert_rel_member(
                                env,
                                &seen_entity_owner,
                                &excluded_entities,
                                &excluded_targets,
                                &explicitly_bound_entities,
                                &explicitly_bound_targets,
                                edge.to_id,
                                param,
                            )
                        });
                        if !from_ok || !to_ok {
                            continue;
                        }
                        insert_member_with_ancestors(
                            &mut insert_member,
                            env,
                            &target.receiver,
                            &rel.from_id,
                            &mut entity_types,
                        )?;
                        if let Some(param) = target.params.first() {
                            insert_member_with_ancestors(
                                &mut insert_member,
                                env,
                                param,
                                edge.to_id,
                                &mut entity_types,
                            )?;
                        }
                        edge.emitted.insert(target.canonical.as_str());
                        edge.pending.push(target.canonical.as_str());
                        changed = true;
                    }
                }
            }
        }
    }

    // Collect unbound-relation and dangling-endpoint diagnostics, and materialize valid edges.
    let mut projected_relations = 0usize;
    let mut dangling_endpoints = Vec::new();
    // Raw relation name -> (facts dropped, first location). A fact is dropped when it reaches
    // no canonical relation and no `bind relation` source.
    let mut unbound: BTreeMap<&str, (usize, &str, usize)> = BTreeMap::new();
    for (rel_idx, rel) in raw_relations.iter().enumerate() {
        let is_bound = declared_matched[rel_idx].is_some()
            || raw_binding(rel_idx).is_some()
            || implications.contains_key(rel.name.as_str());
        if !is_bound {
            unbound
                .entry(rel.name.as_str())
                .and_modify(|e| e.0 += 1)
                .or_insert((1, rel.source_file.as_str(), rel.line));
            continue;
        }
        if !seen_entity_owner.contains_key(rel.from_id.as_str()) {
            dangling_endpoints.push(DanglingEndpoint {
                relation: rel.name.clone(),
                endpoint_id: rel.from_id.clone(),
                role: "from".to_string(),
                source_file: rel.source_file.clone(),
                line: rel.line,
            });
        }
        for to_id in &rel.to_ids {
            if !seen_entity_owner.contains_key(to_id.as_str()) {
                dangling_endpoints.push(DanglingEndpoint {
                    relation: rel.name.clone(),
                    endpoint_id: to_id.clone(),
                    role: "to".to_string(),
                    source_file: rel.source_file.clone(),
                    line: rel.line,
                });
            }
        }
    }

    timing.mark("resolve_relations");

    // 5b. Project validated per-edge tuples into `mm_rels` (every edge already satisfies both
    // receiver and parameter type membership by construction in Pass 5a).
    let mut insert_relation =
        tx.prepare("INSERT INTO mm_rels (canonical_rel, from_id, to_id) VALUES (?1, ?2, ?3)")?;
    for edge in &edges {
        let rel = &raw_relations[edge.rel_idx];
        for canon in &edge.emitted {
            insert_relation.execute(params![canon, rel.from_id, edge.to_id])?;
            projected_relations += 1;
        }
    }

    let unbound_relations = unbound_relation_diagnostics(env, binder, unbound);

    timing.mark("write_relations");

    // 6. Store attributes, now that relations have finished adding types, and validate them:
    // strict presence & type checks grouped by `(root_type, field)` with bounded examples.
    let mut insert_attr = tx.prepare(
        "INSERT INTO mm_attrs (entity_id, attr_name, val_text, val_int, val_bool)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut enum_fields_cache: HashMap<Vec<String>, EnumFields> = HashMap::new();
    let mut dq_groups: BTreeMap<(String, String), DataQualityGroup> = BTreeMap::new();
    for raw in &raw_entities {
        let mut sorted_types: Vec<String> = entity_types
            .get(&raw.id)
            .map(|types| types.iter().cloned().collect())
            .unwrap_or_default();
        sorted_types.sort();
        let enum_fields = match enum_fields_cache.get(&sorted_types) {
            Some(fields) => fields,
            None => enum_fields_cache
                .entry(sorted_types.clone())
                .or_insert_with_key(|types| enum_fields_of(env, types)),
        };
        for (attr_name, val) in canonicalize_enum_attrs(env, enum_fields, &raw.attrs).iter() {
            let (val_text, val_int, val_bool) = json_to_sql_cols(val);
            insert_attr.execute(params![raw.id, attr_name, val_text, val_int, val_bool])?;
        }
        let conflicts = enum_view_conflicts(env, &sorted_types, enum_fields, &raw.attrs);
        let mut checked_fields: HashSet<(&str, &str)> = HashSet::new();
        for canon_ty in &sorted_types {
            let root_ty = env
                .root_entity
                .get(canon_ty.as_str())
                .map(String::as_str)
                .unwrap_or(canon_ty.as_str());
            let Some(declared_fields) = env.entity_fields.get(canon_ty.as_str()) else {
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
    drop((
        insert_entity,
        insert_member,
        insert_class,
        insert_relation,
        insert_attr,
    ));
    tx.commit()?;
    timing.mark("commit");
    Ok(ProjectionResult {
        projected_entities,
        projected_relations,
        unclassified,
        dangling_endpoints,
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

#[allow(clippy::too_many_arguments)]
fn should_insert_rel_member(
    env: &TypeEnv,
    known_entity_ids: &HashMap<&str, (&str, &str)>,
    excluded_entities: &HashSet<String>,
    excluded_targets: &HashSet<(String, String)>,
    explicitly_bound_entities: &HashSet<String>,
    explicitly_bound_targets: &HashSet<(String, String)>,
    entity_id: &str,
    canonical_ty: &str,
) -> bool {
    // Never create ghost `mm_members` rows for dangling relation endpoints.
    if !known_entity_ids.contains_key(entity_id) {
        return false;
    }
    // Never resurrect an entity excluded by `override ... exclude where` if no other binding
    // (or direct canonical type) bound it.
    if excluded_entities.contains(entity_id) && !explicitly_bound_entities.contains(entity_id) {
        return false;
    }
    // Never promote an entity into a type (or subset of a type) it was excluded from unless
    // another binding explicitly bound it there.
    let mut cur = Some(canonical_ty);
    while let Some(ty) = cur {
        let key = (entity_id.to_string(), ty.to_string());
        if excluded_targets.contains(&key) && !explicitly_bound_targets.contains(&key) {
            return false;
        }
        cur = env.subset_parent.get(ty).map(String::as_str);
    }
    true
}

fn insert_member_with_ancestors(
    insert_member: &mut rusqlite::Statement<'_>,
    env: &TypeEnv,
    canonical_ty: &str,
    entity_id: &str,
    entity_types: &mut HashMap<String, HashSet<String>>,
) -> Result<()> {
    let types = entity_types.entry(entity_id.to_string()).or_default();
    let mut cur = Some(canonical_ty);
    while let Some(ty) = cur {
        if !types.insert(ty.to_string()) {
            // An earlier insertion already recorded this type and every ancestor.
            break;
        }
        insert_member.execute(params![ty, entity_id])?;
        cur = env.subset_parent.get(ty).map(String::as_str);
    }
    Ok(())
}

fn resolve_raw_relation_name<'a>(
    env: &'a TypeEnv,
    raw_name: &str,
    from_id: &str,
    entity_types: &HashMap<String, HashSet<String>>,
) -> Result<Option<&'a str>> {
    let from_tys = entity_types.get(from_id);
    let mut candidates = Vec::new();
    for rel in env.metamodels.values().flat_map(|mm| &mm.relations) {
        if rel.canonical == raw_name {
            return Ok(Some(&rel.canonical));
        }
        // Only a bare method may be resolved by receiver membership alone.
        if rel.matches_name(raw_name) {
            let compatible = from_tys.is_some_and(|types| types.contains(&rel.receiver));
            if compatible || raw_name.contains('.') {
                candidates.push((rel.canonical.as_str(), compatible));
            }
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

fn enum_fields_of(env: &TypeEnv, types: &[String]) -> EnumFields {
    let mut out: EnumFields = BTreeMap::new();
    let mut non_enum: BTreeSet<String> = BTreeSet::new();
    for ty in types {
        let Some(fields) = env.entity_fields.get(ty) else {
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
    types: &[String],
    enum_fields: &EnumFields,
    attrs: &BTreeMap<String, serde_json::Value>,
) -> BTreeSet<String> {
    types
        .iter()
        .filter_map(|ty| env.entity_fields.get(ty))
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
/// Arithmetic is exact over `i64`: an overflowing `+`, `-` or scalar `*` is
/// [`RunnerError::Filter`] ([`FilterError::IntegerOverflow`]), never a panic, a wrap or a guessed
/// truth value.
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
        ExprKind::Or(a, b) => eval_filter(env, a, attrs)? || eval_filter(env, b, attrs)?,
        ExprKind::And(a, b) => eval_filter(env, a, attrs)? && eval_filter(env, b, attrs)?,
        ExprKind::Not(a) => !eval_filter(env, a, attrs)?,
        ExprKind::Literal(Literal::Bool(b)) => *b,
        ExprKind::Has { field, .. } => attrs.get(field).is_some_and(|v| !v.is_null()),
        ExprKind::CmpChain { first, rest } => {
            let mut prev_expr = first.as_ref();
            let mut prev = eval_attr_val(env, first, attrs)?;
            for (op, rhs) in rest {
                let rv = eval_attr_val(env, rhs, attrs)?;
                // `==` / `!=` with a boolean formula on either side compares two Bool values, and
                // an absent Bool attribute is `false` there (as in rules: `b` is `b == true`, and
                // comparisons over an absent attribute are false), so `has(x) == b` is total.
                // The coercion is local to this link: the next link sees `rhs`'s own value, as in
                // the pairwise expansion `a == b and b == c`.
                let (l, r) = if matches!(op, CmpOp::Eq | CmpOp::Ne)
                    && (is_bool_formula(prev_expr) || is_bool_formula(rhs))
                {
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
                prev = rv;
                prev_expr = rhs;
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
            let (Some(AttrVal::Int(a)), Some(AttrVal::Int(b))) = (
                eval_attr_val(env, left, attrs)?,
                eval_attr_val(env, right, attrs)?,
            ) else {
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
