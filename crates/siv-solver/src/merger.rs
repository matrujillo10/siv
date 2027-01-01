use crate::error::{Result, SolverError};
use siv_ir::ast::*;
use siv_ir::ir::{CoreFormula, CoreLit, CoreTerm, ResolvedBinder};
use siv_lang::{TypeEnv, lower_exception_guard, lower_rule, match_exception_target};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Deterministic output of the 4-step Model Merger (ADR-008) ready for SMT-LIB2 encoding.
#[derive(Debug, Clone)]
pub struct MergedModel {
    pub env: TypeEnv,
    pub rules: Vec<MergedRule>,
    pub bound_classes: Vec<BoundClass>,
    pub bound_relations: Vec<BoundRelation>,
    pub exceptions: Vec<AppliedException>,
    /// All statically checked declarations, including fingerprints and inactive rules.
    pub exception_count: usize,
    /// Exceptions whose rule exists but is not enabled by the project's `ruleset`. They have no
    /// effect on the model. Report them without evaluating their guards.
    pub inactive_exceptions: Vec<InactiveException>,
    pub opaque_rules: Vec<String>,
}

impl MergedModel {
    pub fn has_temporal_rules(&self) -> bool {
        self.rules
            .iter()
            .any(|r| self.env.rules.get(&r.name).is_some_and(|sig| sig.temporal))
    }
}

/// An `except` item that targets a rule the project's `ruleset` does not enable.
#[derive(Debug, Clone)]
pub struct InactiveException {
    pub fingerprint: bool,
    pub line: usize,
    pub id: String,
    pub rule_name: String,
    pub because: String,
}

#[derive(Debug, Clone)]
pub struct MergedRule {
    pub name: String,
    pub metamodels: Vec<String>,
    pub formula: CoreFormula,
    pub is_prohibition: bool,
    /// Top-level `for` variables `(var_name, canonical_type)`.
    pub for_vars: Vec<(String, String)>,
    /// Optional lowered `when` guard for dead-antecedent / vacuous-truth checks.
    pub when_guard: Option<CoreFormula>,
    /// Indices into `MergedModel.exceptions` that guard this rule.
    pub exception_indices: Vec<usize>,
    /// Resolved rule parameter values (defaults + ruleset overrides) forwarded to custom Back-ends.
    pub params: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BoundClass {
    pub id: String,
    pub source_type: String,
    pub targets: Vec<String>, // Canonical entity/subset names
    /// An active temporal extractor can supply this binding on both sides.
    /// A raw solver model has no producer catalog, so treats bindings as two-sided
    /// in temporal compositions. Project analysis narrows this during supply checks.
    pub temporal: bool,
}

/// A field name shared by two or more targets of one bound class (same type in every target).
///
/// Attributes are encoded per root entity, so `members` lists one `(root_entity, optional)` entry
/// per distinct root entity that declares `field`, ordered by root entity name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedField {
    pub field: String,
    pub members: Vec<(String, bool)>,
}

/// Computes the fields shared by the targets of `bc` (ordered by field name) and validates them.
///
/// A bound class is a single project object that is projected as *every* one of its targets, and the
/// runtime projector stores attributes keyed by `(entity_id, attr_name)`. Two targets that declare
/// the same field name therefore describe the same stored value, which must have the same type in
/// both. If the types differ no value can satisfy both metamodels, so this is a hard error (fail
/// closed) naming the class, both types and the field. Targets that resolve to the same root entity
/// (an entity and its subsets) already share their attributes and are skipped.
///
/// Optionality may differ between targets; the encoder equates presence in that case (a required
/// field counts as always present).
pub fn bound_class_shared_fields(env: &TypeEnv, bc: &BoundClass) -> Result<Vec<SharedField>> {
    // field -> root entity -> (type, optional); roots deduplicated and ordered by name
    let mut by_field: BTreeMap<String, BTreeMap<String, (siv_lang::typecheck::Ty, bool)>> =
        BTreeMap::new();
    let roots: BTreeSet<String> = bc
        .targets
        .iter()
        .map(|t| env.root_entity.get(t).cloned().unwrap_or_else(|| t.clone()))
        .collect();
    for root in &roots {
        if let Some(fields) = env.entity_fields.get(root) {
            for (fname, finfo) in fields {
                by_field
                    .entry(fname.clone())
                    .or_default()
                    .insert(root.clone(), (finfo.ty.clone(), finfo.optional));
            }
        }
    }

    let mut out = Vec::new();
    for (field, owners) in by_field {
        if owners.len() < 2 {
            continue;
        }
        let mut iter = owners.iter();
        let (first_root, (first_ty, _)) = iter.next().expect("at least two owners");
        for (root, (ty, _)) in iter {
            if ty != first_ty {
                return Err(SolverError::MergeError(format!(
                    "bound class '{}' maps to both '{first_root}' and '{root}', which declare field '{field}' with incompatible types ({first_ty} vs {ty}); a bound class is one project object and its attributes are stored once per (entity, attribute name), so shared field names must have the same type. Rename the field in one metamodel or bind the two types through separate classes",
                    bc.id
                )));
            }
        }
        out.push(SharedField {
            field,
            members: owners
                .into_iter()
                .map(|(root, (_, optional))| (root, optional))
                .collect(),
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BoundRelation {
    pub id: String,
    pub source_canonical: String,
    pub source_receiver: String,
    pub source_params: Vec<String>,
    pub target_canonical: String,
    pub target_receiver: String,
    pub target_params: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AppliedException {
    pub id: String,
    /// Declaration line in the project's exceptions.siv, including anonymous declarations.
    pub line: usize,
    pub rule_name: String,
    pub bound_class_id: String,
    /// The variable name in the target rule to which this exception binds.
    pub target_var: String,
    /// Optional extra `when` condition on the target variable.
    pub when_guard: Option<CoreFormula>,
    pub because: String,
}

/// Merge a single package for **L0 (Intrinsic)** verification (no project Binder or Exceptions).
pub fn merge_l0_package(env: &TypeEnv, files: &[SivFile]) -> Result<MergedModel> {
    merge_l0_package_with_params(env, files, &BTreeMap::new())
}

/// Merge a single package for **L0 / L2** verification, applying optional per-rule parameter
/// values from `[l2.params]` in `siv.ruleset.toml` (for rules with required parameters).
pub fn merge_l0_package_with_params(
    env: &TypeEnv,
    files: &[SivFile],
    rule_params: &BTreeMap<String, BTreeMap<String, serde_json::Value>>,
) -> Result<MergedModel> {
    let mut rules = Vec::new();
    let mut opaque_rules = Vec::new();
    let mut seen_rules = std::collections::BTreeSet::new();
    for file in files {
        for decl in &file.declarations {
            match decl {
                Declaration::Rule(r) => {
                    let rname = r.name.as_dotted();
                    seen_rules.insert(rname.clone());
                    let mut overrides = HashMap::new();
                    if let Some(pmap) = rule_params.get(&rname) {
                        for (k, v) in pmap {
                            let Some(param) = r.params.iter().find(|p| &p.name == k) else {
                                return Err(SolverError::MergeError(format!(
                                    "[l2.params.\"{rname}\"].{k}: rule '{rname}' has no parameter '{k}'"
                                )));
                            };
                            let lit = match (param.ty, v) {
                                (siv_ir::ast::PrimType::String, serde_json::Value::String(s)) => {
                                    Literal::String(s.clone())
                                }
                                (siv_ir::ast::PrimType::Bool, serde_json::Value::Bool(b)) => {
                                    Literal::Bool(*b)
                                }
                                (siv_ir::ast::PrimType::Int, serde_json::Value::Number(n)) => {
                                    let i = n.as_i64().ok_or_else(|| {
                                        SolverError::MergeError(format!(
                                            "[l2.params.\"{rname}\"].{k}: integer out of i64 range or non-integer number '{n}'"
                                        ))
                                    })?;
                                    Literal::Int(i)
                                }
                                (expected_ty, other) => {
                                    return Err(SolverError::MergeError(format!(
                                        "[l2.params.\"{rname}\"].{k}: expected {expected_ty}, got {other}"
                                    )));
                                }
                            };
                            overrides.insert(k.clone(), lit);
                        }
                    }
                    rules.push(build_merged_rule(env, r, &overrides)?);
                }
                Declaration::OpaqueRule(o) => {
                    opaque_rules.push(o.name.as_dotted());
                }
                _ => {}
            }
        }
    }

    for rname in rule_params.keys() {
        if !seen_rules.contains(rname) {
            if opaque_rules.iter().any(|o| o == rname) {
                return Err(SolverError::MergeError(format!(
                    "[l2.params.\"{rname}\"]: opaque rule '{rname}' does not accept parameters"
                )));
            }
            return Err(SolverError::MergeError(format!(
                "[l2.params.\"{rname}\"]: unknown rule '{rname}' in ruleset package"
            )));
        }
    }

    Ok(MergedModel {
        env: env.clone(),
        rules,
        bound_classes: Vec::new(),
        bound_relations: Vec::new(),
        exceptions: Vec::new(),
        exception_count: 0,
        inactive_exceptions: Vec::new(),
        opaque_rules,
    })
}

/// Merge an entire consumer project for **L1 (Composed)** verification (ADR-008 Steps 1-4).
pub fn merge_l1_project(
    env: &TypeEnv,
    all_rule_decls: &[RuleDecl],
    all_opaque_decls: &[OpaqueRuleDecl],
    ruleset: Option<&RulesetDecl>,
    resolved_binder: &ResolvedBinder,
    exceptions_decl: Option<&ExceptionsDecl>,
) -> Result<MergedModel> {
    // Index available rules
    let rule_map: BTreeMap<String, &RuleDecl> = all_rule_decls
        .iter()
        .map(|r| (r.name.as_dotted(), r))
        .collect();
    let opaque_map: BTreeMap<String, &OpaqueRuleDecl> = all_opaque_decls
        .iter()
        .map(|o| (o.name.as_dotted(), o))
        .collect();

    struct BindingLookupEntry {
        source_type: String,
        filter_key: Option<String>,
        bc_id: String,
        explicit_name: Option<String>,
        short_label: Option<String>,
        targets: Vec<String>,
    }

    // Step 2: Inclusion-based metamodel fusion from flattened Binder
    let mut bound_classes = Vec::new();
    let mut binding_lookup: Vec<BindingLookupEntry> = Vec::new();
    let all_mms: Vec<String> = Vec::new();

    for (idx, b) in resolved_binder.bindings.iter().enumerate() {
        let id = b
            .qualified_name
            .clone()
            .unwrap_or_else(|| format!("bind_{idx}_{}", b.source_type));
        let explicit_name = b.qualified_name.clone();
        let short_label = b
            .qualified_name
            .as_deref()
            .and_then(|q| q.rsplit('.').next())
            .map(String::from);
        let mut canon_targets = Vec::new();
        for t in &b.targets {
            let qi = QualIdent::new(
                t.split('.').map(String::from).collect(),
                b.defined_in.clone(),
            );
            canon_targets.push(env.resolve_entity_or_subset(&all_mms, &qi)?);
        }
        let filter_key = b.filter.as_ref().map(Expr::structural_key);
        binding_lookup.push(BindingLookupEntry {
            source_type: b.source_type.clone(),
            filter_key,
            bc_id: id.clone(),
            explicit_name,
            short_label,
            targets: canon_targets.clone(),
        });
        let bc = BoundClass {
            id,
            source_type: b.source_type.clone(),
            targets: canon_targets,
            temporal: true,
        };
        // Fail closed on shared field names with incompatible types (also re-checked by the encoder).
        bound_class_shared_fields(env, &bc)?;
        bound_classes.push(bc);
    }

    let mut bound_relations = Vec::new();
    for rb in &resolved_binder.relation_bindings {
        let src_qi = QualIdent::new(
            rb.source_relation.split('.').map(String::from).collect(),
            rb.defined_in.clone(),
        );
        // A source qualified by a declared metamodel (`StorageAsset.PurgeJob.purges`) is a
        // metamodel relation and must resolve: an unresolved one is a typo, not something to skip.
        // Any other source (`k8s.Service.fronts`) is a raw extractor relation, projected at runtime
        // and not part of the rule metamodels, so it implies no L1 constraint.
        let src_info = match env.resolve_relation_by_qual(&src_qi) {
            Ok(info) => info,
            Err(e) if src_qi.parts.len() <= 3 && env.metamodels.contains_key(&src_qi.parts[0]) => {
                return Err(SolverError::MergeError(format!(
                    "relation binding source '{}' names metamodel '{}' but does not resolve to a declared relation ({e})",
                    rb.source_relation, src_qi.parts[0]
                )));
            }
            Err(e)
                if env
                    .metamodels
                    .values()
                    .flat_map(|mm| mm.relations.iter())
                    .filter(|rel| rel.matches_name(&rb.source_relation))
                    .nth(1)
                    .is_some() =>
            {
                return Err(SolverError::MergeError(format!(
                    "relation binding source '{}' is ambiguous ({e})",
                    rb.source_relation
                )));
            }
            Err(_) => continue,
        };
        for target_str in &rb.targets {
            let tgt_qi = QualIdent::new(
                target_str.split('.').map(String::from).collect(),
                rb.defined_in.clone(),
            );
            let tgt_info = env.resolve_relation_by_qual(&tgt_qi)?;
            if src_info.params.len() != tgt_info.params.len() {
                return Err(SolverError::MergeError(format!(
                    "relation binding '{}' -> '{}' arity mismatch ({} vs {})",
                    src_info.canonical,
                    tgt_info.canonical,
                    src_info.params.len(),
                    tgt_info.params.len()
                )));
            }
            bound_relations.push(BoundRelation {
                id: format!("{}->{}", src_info.canonical, tgt_info.canonical),
                source_canonical: src_info.canonical.clone(),
                source_receiver: src_info.receiver.clone(),
                source_params: src_info.params.clone(),
                target_canonical: tgt_info.canonical,
                target_receiver: tgt_info.receiver,
                target_params: tgt_info.params,
            });
        }
    }

    // Step 3: Select active rules & substitute parameters + inline predicates
    let mut rules = Vec::new();
    let mut opaque_rules = Vec::new();
    if let Some(rs) = ruleset {
        for use_item in &rs.uses {
            let rname = use_item.rule.as_dotted();
            if let Some(&rdecl) = rule_map.get(&rname) {
                let mut overrides = HashMap::new();
                for (k, v, _) in &use_item.args {
                    overrides.insert(k.clone(), v.clone());
                }
                rules.push(build_merged_rule(env, rdecl, &overrides)?);
            } else if opaque_map.contains_key(&rname) {
                opaque_rules.push(rname);
            } else {
                return Err(SolverError::MergeError(format!(
                    "ruleset '{}' references unknown rule '{rname}'",
                    rs.name
                )));
            }
        }
    } else {
        for rdecl in all_rule_decls {
            rules.push(build_merged_rule(env, rdecl, &HashMap::new())?);
        }
        for odecl in all_opaque_decls {
            opaque_rules.push(odecl.name.as_dotted());
        }
    }

    // Step 4: Match & attach typed Exceptions onto target rules
    let mut applied_exceptions = Vec::new();
    let mut inactive_exceptions = Vec::new();
    if let Some(excs) = exceptions_decl {
        for (eidx, item) in excs.items.iter().enumerate() {
            let rname = item.rule.as_dotted();
            let rule_pos = rules.iter().position(|r| r.name == rname);
            // An active fingerprint needs no guard. Inactive fingerprints still need
            // a diagnostic, including those declared on disabled opaque rules.
            let fingerprint = item.fingerprint.is_some();
            if fingerprint && (rule_pos.is_some() || opaque_rules.contains(&rname)) {
                continue;
            }
            let Some(rule_pos) = rule_pos else {
                if rule_map.contains_key(&rname) || (fingerprint && opaque_map.contains_key(&rname))
                {
                    // The rule exists but the `ruleset` does not enable it: the exception has no
                    // effect. It stays accepted (the typechecker already validated it) and is
                    // reported by the authoring check and the runtime usage summary.
                    inactive_exceptions.push(InactiveException {
                        fingerprint,
                        line: item.span.line,
                        id: item
                            .name
                            .clone()
                            .unwrap_or_else(|| format!("exc_{eidx}_{rname}")),
                        rule_name: rname,
                        because: item.because.clone(),
                    });
                    continue;
                }
                return Err(SolverError::MergeError(format!(
                    "at {}: exception references {} rule '{rname}'",
                    item.span,
                    if opaque_map.contains_key(&rname) {
                        "opaque"
                    } else {
                        "unknown"
                    }
                )));
            };

            // Match `for <binding_name>` or `for <source_type> [where <filter>]` to a BoundClass
            // without any silent fallback to an unrelated binding.
            let src_ty = item.source_type.as_dotted();
            let exc_filter_key = item.source_filter.as_ref().map(Expr::structural_key);

            let matched = if exc_filter_key.is_none() {
                // Only match explicit user-declared names (never synthetic `bind_N_*` IDs).
                let by_exact_name = binding_lookup
                    .iter()
                    .find(|e| e.explicit_name.as_deref() == Some(src_ty.as_str()));
                if let Some(entry) = by_exact_name {
                    Some(entry)
                } else {
                    let by_short: Vec<&BindingLookupEntry> = binding_lookup
                        .iter()
                        .filter(|e| e.short_label.as_deref() == Some(src_ty.as_str()))
                        .collect();
                    let by_source: Vec<&BindingLookupEntry> = binding_lookup
                        .iter()
                        .filter(|e| e.source_type == src_ty && e.filter_key.is_none())
                        .collect();
                    if !by_short.is_empty() && !by_source.is_empty() {
                        return Err(SolverError::MergeError(format!(
                            "at {}: exception for rule '{rname}' target '{src_ty}' is ambiguous between a binding label and source type '{src_ty}'; use a qualified binding name",
                            item.span
                        )));
                    } else if by_short.len() == 1 {
                        Some(by_short[0])
                    } else if by_short.len() > 1 {
                        return Err(SolverError::MergeError(format!(
                            "at {}: exception for rule '{rname}' references ambiguous binding name '{src_ty}'; use a qualified binding name",
                            item.span
                        )));
                    } else {
                        by_source.into_iter().next()
                    }
                }
            } else {
                binding_lookup
                    .iter()
                    .find(|e| e.source_type == src_ty && e.filter_key == exc_filter_key)
            };

            let Some(entry) = matched else {
                return Err(SolverError::MergeError(format!(
                    "at {}: exception for rule '{rname}' targets '{src_ty}'{} which does not match any bound class (hint: reference the binding by name, e.g. `except {rname} for <binding_name>`)",
                    item.span,
                    if item.source_filter.is_some() {
                        " with a `where` filter"
                    } else {
                        ""
                    }
                )));
            };
            let bc_id = &entry.bc_id;
            let bc_targets = &entry.targets;

            // The same matching the typechecker applies when it validates the exception.
            let target_var = match_exception_target(
                env,
                rules[rule_pos]
                    .for_vars
                    .iter()
                    .map(|(n, t)| (n.as_str(), t.as_str())),
                bc_targets,
            )
            .map(String::from)
            .ok_or_else(|| {
                SolverError::MergeError(format!(
                    "exception for rule '{rname}' on bound class '{bc_id}' does not match any quantified variable of '{rname}'"
                ))
            })?;

            // The guard is resolved and lowered by siv-lang's resolver (bare names are fields of
            // `target_var`); nothing is re-resolved here.
            let lowered_when = match &item.when {
                Some(when_expr) => Some(lower_exception_guard(
                    env,
                    &target_var,
                    bc_targets,
                    when_expr,
                )?),
                None => None,
            };

            let exc_idx = applied_exceptions.len();
            applied_exceptions.push(AppliedException {
                line: item.span.line,
                id: item
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("exc_{eidx}_{rname}")),
                rule_name: rname,
                bound_class_id: bc_id.clone(),
                target_var,
                when_guard: lowered_when,
                because: item.because.clone(),
            });
            rules[rule_pos].exception_indices.push(exc_idx);
        }
    }

    Ok(MergedModel {
        env: env.clone(),
        rules,
        bound_classes,
        bound_relations,
        exceptions: applied_exceptions,
        exception_count: exceptions_decl.map_or(0, |e| e.items.len()),
        inactive_exceptions,
        opaque_rules,
    })
}

fn build_merged_rule(
    env: &TypeEnv,
    rule: &RuleDecl,
    overrides: &HashMap<String, Literal>,
) -> Result<MergedRule> {
    // Resolution and lowering happen once, in siv-lang; the merger only assembles the parts.
    let lowered = lower_rule(env, rule, overrides)?;
    let json_params: BTreeMap<String, serde_json::Value> = lowered
        .params
        .iter()
        .map(|(k, v)| (k.clone(), literal_to_json(v)))
        .collect();

    Ok(MergedRule {
        name: lowered.name.clone(),
        metamodels: lowered.metamodels.clone(),
        formula: lowered.formula(),
        is_prohibition: lowered.kind == InvariantKind::Prohibition,
        for_vars: lowered.vars.clone(),
        when_guard: lowered.guard.clone(),
        exception_indices: Vec::new(),
        params: json_params,
    })
}

fn literal_to_json(lit: &Literal) -> serde_json::Value {
    match lit {
        Literal::String(s) => serde_json::Value::String(s.clone()),
        Literal::Int(n) => serde_json::Value::Number((*n).into()),
        Literal::Bool(b) => serde_json::Value::Bool(*b),
        Literal::EnumRef(qi) => serde_json::Value::String(qi.as_dotted()),
    }
}

/// Helper used by `smt.rs` to find every string literal referenced inside a `CoreFormula`.
pub fn collect_formula_strings(f: &CoreFormula, out: &mut Vec<String>) {
    collect_formula_text(f, out, &mut Default::default(), &mut Vec::new());
}

pub(crate) fn collect_formula_text<'a>(
    f: &'a CoreFormula,
    out: &mut Vec<String>,
    text: &mut crate::smt::text::TextDomain,
    vars: &mut Vec<(&'a str, &'a str)>,
) {
    match f {
        CoreFormula::BoolLit(_)
        | CoreFormula::Rel { .. }
        | CoreFormula::Reaches { .. }
        | CoreFormula::Temporal { .. }
        | CoreFormula::HasPrevious { .. }
        | CoreFormula::Has { .. } => {}
        CoreFormula::Not(a) => collect_formula_text(a, out, text, vars),
        CoreFormula::And(v) | CoreFormula::Or(v) => {
            for x in v {
                collect_formula_text(x, out, text, vars);
            }
        }
        CoreFormula::Implies(a, b) => {
            collect_formula_text(a, out, text, vars);
            collect_formula_text(b, out, text, vars);
        }
        CoreFormula::Forall { var, ty, body } | CoreFormula::Exists { var, ty, body } => {
            vars.push((var, ty));
            collect_formula_text(body, out, text, vars);
            vars.pop();
        }
        CoreFormula::Cmp { op, left, right } => {
            text.collect(*op, left, right, vars);
            collect_term_strings(left, out, text, vars);
            collect_term_strings(right, out, text, vars);
        }
    }
}

fn collect_term_strings<'a>(
    t: &'a CoreTerm,
    out: &mut Vec<String>,
    text: &mut crate::smt::text::TextDomain,
    vars: &mut Vec<(&'a str, &'a str)>,
) {
    match t {
        CoreTerm::Literal(CoreLit::String(s)) if !out.contains(s) => {
            out.push(s.clone());
        }
        CoreTerm::Arith { left, right, .. } => {
            collect_term_strings(left, out, text, vars);
            collect_term_strings(right, out, text, vars);
        }
        CoreTerm::Scale { term, .. } => collect_term_strings(term, out, text, vars),
        CoreTerm::Count { var, ty, filter }
        | CoreTerm::Aggregate {
            var, ty, filter, ..
        } => {
            vars.push((var, ty));
            if let CoreTerm::Aggregate { value, .. } = t {
                collect_term_strings(value, out, text, vars);
            }
            if let Some(f) = filter {
                collect_formula_text(f, out, text, vars);
            }
            vars.pop();
        }
        _ => {}
    }
}
