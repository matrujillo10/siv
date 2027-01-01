mod decls;
mod env;
mod expr;
mod filter;
mod names;

pub use env::{
    EntityInfo, EnumInfo, FieldInfo, MetamodelInfo, RelationInfo, RuleSignature, SubsetInfo, Ty,
    TypeEnv,
};

use crate::error::{LangError, Result};
use crate::resolved::ResolvedRule;
pub use decls::match_exception_target;
use decls::{
    BindingInfo, check_binder, check_binder_filter_expr, check_exceptions, check_predicate_cycles,
    check_predicate_decl, check_rule, check_ruleset, check_scenario, check_unused_predicate,
};
pub(crate) use expr::resolve_exception_guard;
pub use filter::{filter_formula_peer, filter_shape_errors, text_filter};
use names::declare_once;
use siv_ir::Span;
use siv_ir::ast::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub fn typecheck_files(files: &[SivFile]) -> Result<TypeEnv> {
    let mut env = TypeEnv::default();
    let mut errors = Vec::new();
    let mut subset_spans: HashMap<String, Span> = HashMap::new();

    collect_metamodel_shells(files, &mut env, &mut errors);
    resolve_metamodel_members(files, &mut env, &mut subset_spans, &mut errors);
    check_subset_cycles_and_inherit_fields(&mut env, &subset_spans, &mut errors);
    if !errors.is_empty() {
        return finish_errors(env, errors);
    }
    collect_predicates_and_rules(files, &mut env, &mut errors);
    check_predicate_cycles(&env.predicates, &mut errors);
    let resolved = check_all_declarations(files, &env, &mut errors);
    env.resolved_rules = resolved;

    finish_errors(env, errors)
}

/// Type-checks a standalone `.siv` `scenario` declaration against an existing `TypeEnv`
/// (enforcing declared fields, types, required-field presence, and relation signatures).
pub fn typecheck_scenario(env: &TypeEnv, sc: &ScenarioDecl) -> Result<()> {
    let mut errors = Vec::new();
    check_scenario(env, sc, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else if errors.len() == 1 {
        Err(errors.into_iter().next().unwrap())
    } else {
        Err(LangError::Multiple(errors))
    }
}

/// Type-checks a binder or `override ... exclude where` filter expression against a known
/// source type and bound metamodel targets (used after binder flattening so overrides inherit
/// their target binding's types).
pub fn typecheck_binder_filter(
    env: &TypeEnv,
    expr: &Expr,
    src_canon: Option<&str>,
    target_canons: &[String],
) -> Result<()> {
    let mut errors = Vec::new();
    check_binder_filter_expr(env, expr, src_canon, target_canons, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else if errors.len() == 1 {
        Err(errors.into_iter().next().unwrap())
    } else {
        Err(LangError::Multiple(errors))
    }
}

fn finish_errors(env: TypeEnv, errors: Vec<LangError>) -> Result<TypeEnv> {
    if errors.is_empty() {
        Ok(env)
    } else if errors.len() == 1 {
        Err(errors.into_iter().next().unwrap())
    } else {
        Err(LangError::Multiple(errors))
    }
}

/// Pass 1: Collect metamodel shells (enums, entities, subsets) so forward references resolve.
///
/// Enums, entities and subsets share one type namespace per metamodel; the first declaration of
/// a name wins and every later clash is reported at the later declaration, naming the first.
fn collect_metamodel_shells(files: &[SivFile], env: &mut TypeEnv, errors: &mut Vec<LangError>) {
    let mut metamodel_spans: HashMap<String, Span> = HashMap::new();
    for file in files {
        for decl in &file.declarations {
            let Declaration::Metamodel(mm) = decl else {
                continue;
            };
            if let Some(first) = declare_once(&mut metamodel_spans, &mm.name, &mm.span) {
                errors.push(LangError::Type {
                    span: mm.span.clone(),
                    message: format!(
                        "duplicate metamodel '{}' (first declared at {first})",
                        mm.name
                    ),
                });
                continue;
            }
            let mut info = MetamodelInfo {
                name: mm.name.clone(),
                enums: BTreeMap::new(),
                entities: BTreeMap::new(),
                subsets: BTreeMap::new(),
                relations: Vec::new(),
            };
            let mut type_names: HashMap<String, (&'static str, Span)> = HashMap::new();
            for member in &mm.members {
                if let Some((kind, name, span)) = type_member(member) {
                    if let Some((first_kind, first_span)) = type_names.get(name) {
                        errors.push(LangError::Type {
                            span: span.clone(),
                            message: format!(
                                "duplicate {kind} '{name}' in metamodel '{}': the name is already declared as {first_kind} at {first_span}",
                                mm.name
                            ),
                        });
                        continue;
                    }
                    type_names.insert(name.to_string(), (kind, span.clone()));
                }
                match member {
                    MetamodelMember::Enum(en) => {
                        let mut variants = BTreeSet::new();
                        let mut variant_spans: HashMap<String, Span> = HashMap::new();
                        for (i, v) in en.variants.iter().enumerate() {
                            let vspan = en.variant_spans.get(i).unwrap_or(&en.span);
                            if let Some(first) = declare_once(&mut variant_spans, v, vspan) {
                                errors.push(LangError::Type {
                                    span: vspan.clone(),
                                    message: format!(
                                        "duplicate variant '{v}' in enum '{}' (first declared at {first})",
                                        en.name
                                    ),
                                });
                            }
                            variants.insert(v.clone());
                        }
                        let canonical = format!("{}.{}", mm.name, en.name);
                        env.enums.insert(canonical.clone(), variants.clone());
                        info.enums.insert(
                            en.name.clone(),
                            EnumInfo {
                                canonical,
                                variants,
                            },
                        );
                    }
                    MetamodelMember::Entity(ent) => {
                        let canonical = format!("{}.{}", mm.name, ent.name);
                        info.entities.insert(
                            ent.name.clone(),
                            EntityInfo {
                                canonical,
                                fields: BTreeMap::new(),
                            },
                        );
                    }
                    MetamodelMember::Subset(sub) => {
                        let canonical = format!("{}.{}", mm.name, sub.name);
                        info.subsets.insert(
                            sub.name.clone(),
                            SubsetInfo {
                                canonical,
                                parent: String::new(),
                            },
                        );
                    }
                    MetamodelMember::Relation(_) => {}
                }
            }
            env.metamodels.insert(mm.name.clone(), info);
        }
    }
}

/// Kind, name and span of a metamodel member that lives in the shared type namespace.
fn type_member(member: &MetamodelMember) -> Option<(&'static str, &str, &Span)> {
    match member {
        MetamodelMember::Enum(en) => Some(("enum", en.name.as_str(), &en.span)),
        MetamodelMember::Entity(ent) => Some(("entity", ent.name.as_str(), &ent.span)),
        MetamodelMember::Subset(sub) => Some(("subset", sub.name.as_str(), &sub.span)),
        MetamodelMember::Relation(_) => None,
    }
}

/// Pass 2: Resolve entity fields, subset parents, and relation signatures.
fn resolve_metamodel_members(
    files: &[SivFile],
    env: &mut TypeEnv,
    subset_spans: &mut HashMap<String, Span>,
    errors: &mut Vec<LangError>,
) {
    let mut seen_metamodels: HashSet<&str> = HashSet::new();
    // A relation is identified by its receiver and name alone, whichever metamodel declares it,
    // so uniqueness is checked across all metamodels.
    let mut relation_spans: HashMap<String, Span> = HashMap::new();
    for file in files {
        for decl in &file.declarations {
            let Declaration::Metamodel(mm) = decl else {
                continue;
            };
            // A repeated metamodel was reported in pass 1 and must not be merged into the first.
            if !seen_metamodels.insert(mm.name.as_str()) {
                continue;
            }
            // Same first-wins rule as pass 1: later members clashing in the type namespace were
            // already reported there and are skipped here.
            let mut seen_types: HashSet<&str> = HashSet::new();
            for member in &mm.members {
                if let Some((_, name, _)) = type_member(member)
                    && !seen_types.insert(name)
                {
                    continue;
                }
                match member {
                    MetamodelMember::Entity(ent) => {
                        let mut resolved_fields = BTreeMap::new();
                        let mut field_spans: HashMap<String, Span> = HashMap::new();
                        for f in &ent.fields {
                            if let Some(first) = declare_once(&mut field_spans, &f.name, &f.span) {
                                errors.push(LangError::Type {
                                    span: f.span.clone(),
                                    message: format!(
                                        "duplicate field '{}' on entity '{}' (first declared at {first})",
                                        f.name, ent.name
                                    ),
                                });
                                continue;
                            }
                            let ty = match &f.ty {
                                TypeRef::Prim(p) => Ok(Ty::Prim(*p)),
                                TypeRef::Named(qi) => env
                                    .resolve_declared_enum(&mm.name, qi)
                                    .map(Ty::Enum)
                                    .map_err(|e| {
                                        field_type_error(env, &mm.name, &ent.name, f, qi, e)
                                    }),
                            };
                            match ty {
                                Ok(t) => {
                                    resolved_fields.insert(
                                        f.name.clone(),
                                        FieldInfo {
                                            ty: t,
                                            optional: f.optional,
                                        },
                                    );
                                }
                                Err(e) => errors.push(e),
                            }
                        }
                        let canonical = format!("{}.{}", mm.name, ent.name);
                        env.entity_fields
                            .insert(canonical.clone(), resolved_fields.clone());
                        env.root_entity.insert(canonical.clone(), canonical);
                        if let Some(mmi) = env.metamodels.get_mut(&mm.name)
                            && let Some(ei) = mmi.entities.get_mut(&ent.name)
                        {
                            ei.fields = resolved_fields;
                        }
                    }
                    MetamodelMember::Subset(sub) => {
                        match env.resolve_declared_type(&mm.name, &sub.parent) {
                            Ok(parent_canon) => {
                                let canonical = format!("{}.{}", mm.name, sub.name);
                                subset_spans.insert(canonical.clone(), sub.span.clone());
                                env.subset_parent
                                    .insert(canonical.clone(), parent_canon.clone());
                                if let Some(mmi) = env.metamodels.get_mut(&mm.name)
                                    && let Some(si) = mmi.subsets.get_mut(&sub.name)
                                {
                                    si.parent = parent_canon;
                                }
                            }
                            Err(e) => errors.push(e),
                        }
                    }
                    MetamodelMember::Relation(rel) => {
                        if rel.params.len() != 1 {
                            errors.push(LangError::Type {
                                span: rel.span.clone(),
                                message: format!(
                                    "relation '{}.{}' has arity {} (v1 only supports binary relations with exactly 1 target parameter)",
                                    rel.receiver.as_dotted(),
                                    rel.name,
                                    rel.params.len()
                                ),
                            });
                            continue;
                        }
                        let recv = env.resolve_declared_type(&mm.name, &rel.receiver);
                        let mut param_canons = Vec::new();
                        let mut ok = true;
                        for p in &rel.params {
                            match env.resolve_declared_type(&mm.name, p) {
                                Ok(pc) => param_canons.push(pc),
                                Err(e) => {
                                    errors.push(e);
                                    ok = false;
                                }
                            }
                        }
                        match recv {
                            Ok(recv_canon) if ok => {
                                let canonical = format!("{recv_canon}.{}", rel.name);
                                if let Some(first) =
                                    declare_once(&mut relation_spans, &canonical, &rel.span)
                                {
                                    errors.push(LangError::Type {
                                        span: rel.span.clone(),
                                        message: format!(
                                            "duplicate relation '{canonical}' (first declared at {first})"
                                        ),
                                    });
                                    continue;
                                }
                                if let Some(mmi) = env.metamodels.get_mut(&mm.name) {
                                    mmi.relations.push(RelationInfo {
                                        canonical,
                                        name: rel.name.clone(),
                                        receiver: recv_canon,
                                        params: param_canons,
                                    });
                                }
                            }
                            Err(e) => errors.push(e),
                            _ => {}
                        }
                    }
                    MetamodelMember::Enum(_) => {}
                }
            }
        }
    }
}

/// Explains why a field's named type is not usable: entity-typed fields are not part of the
/// language (relations model references between entities), anything else is simply unknown.
fn field_type_error(
    env: &TypeEnv,
    home: &str,
    entity: &str,
    field: &FieldDecl,
    ty: &QualIdent,
    enum_err: LangError,
) -> LangError {
    if env.resolve_declared_type(home, ty).is_ok() {
        return LangError::Type {
            span: ty.span.clone(),
            message: format!(
                "field '{}' of entity '{entity}' has entity type '{ty}'; entity-typed fields are not supported, declare a relation instead (e.g. `relation {entity}.{}({ty})`)",
                field.name, field.name
            ),
        };
    }
    if ty.parts.len() == 1 {
        return LangError::Type {
            span: ty.span.clone(),
            message: format!(
                "field '{}' of entity '{entity}' has unknown type '{ty}' (expected String, Int, Bool, or an enum declared in this metamodel)",
                field.name
            ),
        };
    }
    enum_err
}

/// Detect cycles in subset inheritance (with accurate declaration spans) and propagate root fields.
fn check_subset_cycles_and_inherit_fields(
    env: &mut TypeEnv,
    subset_spans: &HashMap<String, Span>,
    errors: &mut Vec<LangError>,
) {
    let mut subset_keys: Vec<String> = env.subset_parent.keys().cloned().collect();
    subset_keys.sort();
    let mut reported_cycle_members: HashSet<String> = HashSet::new();
    for sk in subset_keys {
        let mut cur = sk.as_str();
        let mut seen = HashSet::new();
        seen.insert(cur);
        let mut cycle = false;
        while let Some(parent) = env.subset_parent.get(cur) {
            if !seen.insert(parent.as_str()) {
                cycle = true;
                break;
            }
            cur = parent.as_str();
        }
        if cycle {
            if !reported_cycle_members.contains(&sk) {
                for member in &seen {
                    reported_cycle_members.insert((*member).to_string());
                }
                errors.push(LangError::Type {
                    span: subset_spans.get(&sk).cloned().unwrap_or_default(),
                    message: format!("cyclic subset inheritance involving '{sk}'"),
                });
            }
        } else {
            env.root_entity.insert(sk.clone(), cur.to_string());
            if let Some(fields) = env.entity_fields.get(cur).cloned() {
                env.entity_fields.insert(sk, fields);
            }
        }
    }
}

/// Pass 3: Collect predicate and rule signatures, and keep one name table per declaration kind
/// (predicate, rule, ruleset, binder, exceptions, scenario) across all files.
fn collect_predicates_and_rules(files: &[SivFile], env: &mut TypeEnv, errors: &mut Vec<LangError>) {
    let mut predicate_spans: HashMap<String, Span> = HashMap::new();
    // Rules and opaque rules share one namespace: `ruleset` and `exceptions` refer to either.
    let mut rule_spans: HashMap<String, Span> = HashMap::new();
    let mut ruleset_spans: HashMap<String, Span> = HashMap::new();
    let mut binder_spans: HashMap<String, Span> = HashMap::new();
    let mut exceptions_spans: HashMap<String, Span> = HashMap::new();
    let mut scenario_spans: HashMap<String, Span> = HashMap::new();
    let mut dup = |kind: &str, name: &str, span: &Span, first: Span| {
        errors.push(LangError::Type {
            span: span.clone(),
            message: format!("duplicate {kind} '{name}' (first declared at {first})"),
        });
    };
    for file in files {
        for decl in &file.declarations {
            match decl {
                Declaration::Predicate(pred) => {
                    if let Some(first) = declare_once(&mut predicate_spans, &pred.name, &pred.span)
                    {
                        dup("predicate", &pred.name, &pred.span, first);
                    } else {
                        env.predicates.insert(pred.name.clone(), pred.clone());
                    }
                }
                Declaration::Rule(rule) => {
                    let rname = rule.name.as_dotted();
                    if let Some(first) = declare_once(&mut rule_spans, &rname, &rule.span) {
                        dup("rule", &rname, &rule.span, first);
                    } else {
                        let mms: Vec<String> =
                            rule.metamodels.iter().map(|m| m.as_dotted()).collect();
                        env.rules.insert(
                            rname.clone(),
                            RuleSignature {
                                name: rname,
                                allow_baseline: rule.allow_baseline,
                                baseline_limit: rule.baseline_limit.clone(),
                                is_opaque: false,
                                temporal: rule.temporal,
                                params: rule.params.clone(),
                                metamodels: mms,
                            },
                        );
                    }
                }
                Declaration::OpaqueRule(rule) => {
                    let rname = rule.name.as_dotted();
                    if let Some(first) = declare_once(&mut rule_spans, &rname, &rule.span) {
                        dup("rule", &rname, &rule.span, first);
                    } else {
                        let mms: Vec<String> =
                            rule.metamodels.iter().map(|m| m.as_dotted()).collect();
                        env.rules.insert(
                            rname.clone(),
                            RuleSignature {
                                name: rname,
                                allow_baseline: rule.allow_baseline,
                                baseline_limit: None,
                                is_opaque: true,
                                temporal: false,
                                params: Vec::new(),
                                metamodels: mms,
                            },
                        );
                    }
                }
                Declaration::Ruleset(rs) => {
                    if let Some(first) = declare_once(&mut ruleset_spans, &rs.name, &rs.span) {
                        dup("ruleset", &rs.name, &rs.span, first);
                    }
                }
                Declaration::Binder(b) => {
                    if let Some(first) = declare_once(&mut binder_spans, &b.name, &b.span) {
                        dup("binder", &b.name, &b.span, first);
                    }
                }
                Declaration::Exceptions(excs) => {
                    if let Some(first) = declare_once(&mut exceptions_spans, &excs.name, &excs.span)
                    {
                        dup("exceptions block", &excs.name, &excs.span, first);
                    }
                }
                Declaration::Scenario(sc) => {
                    if let Some(first) = declare_once(&mut scenario_spans, &sc.name, &sc.span) {
                        dup("scenario", &sc.name, &sc.span, first);
                    }
                }
                Declaration::Metamodel(_) | Declaration::Governance(_) => {}
            }
        }
    }
}

/// Pass 4: Typecheck all declaration bodies once the symbol table is complete, resolving every
/// name in every rule body. Returns the resolved rules (complete only when no error was reported).
fn check_all_declarations(
    files: &[SivFile],
    env: &TypeEnv,
    errors: &mut Vec<LangError>,
) -> BTreeMap<String, ResolvedRule> {
    let mut resolved: BTreeMap<String, ResolvedRule> = BTreeMap::new();
    let used_predicates: RefCell<BTreeSet<String>> = RefCell::new(BTreeSet::new());
    // Composition context for `exceptions`: the rule declarations (for their `for` variables)
    // and every named/unnamed binding visible in the files being checked.
    let mut rule_decls: HashMap<String, &RuleDecl> = HashMap::new();
    let mut bindings: Vec<BindingInfo<'_>> = Vec::new();
    for file in files {
        for decl in &file.declarations {
            match decl {
                Declaration::Rule(rule) => {
                    rule_decls.entry(rule.name.as_dotted()).or_insert(rule);
                }
                Declaration::Binder(binder) => {
                    bindings.extend(BindingInfo::from_binder(binder));
                }
                _ => {}
            }
        }
    }
    for file in files {
        for decl in &file.declarations {
            match decl {
                Declaration::Predicate(pred) => check_predicate_decl(pred, errors),
                Declaration::Rule(rule) => {
                    let local = RefCell::new(BTreeSet::new());
                    if let Some(r) = check_rule(env, &local, rule, errors) {
                        resolved.entry(r.name.clone()).or_insert(r);
                    }
                    used_predicates.borrow_mut().extend(local.into_inner());
                }
                Declaration::OpaqueRule(rule) => {
                    for mm in &rule.metamodels {
                        if !env.metamodels.contains_key(&mm.as_dotted()) {
                            errors.push(LangError::Type {
                                span: mm.span.clone(),
                                message: format!("unknown metamodel '{}'", mm.as_dotted()),
                            });
                        }
                    }
                }
                Declaration::Ruleset(rs) => check_ruleset(env, rs, errors),
                Declaration::Binder(binder) => check_binder(env, binder, errors),
                Declaration::Exceptions(excs) => {
                    check_exceptions(env, excs, &rule_decls, &bindings, errors)
                }
                Declaration::Scenario(sc) => check_scenario(env, sc, errors),
                Declaration::Metamodel(_) | Declaration::Governance(_) => {}
            }
        }
    }

    // A predicate is resolved where it is called, so predicates that no (checked) rule calls get
    // their body checked on their own.
    for file in files {
        for decl in &file.declarations {
            if let Declaration::Predicate(pred) = decl
                && env
                    .predicates
                    .get(&pred.name)
                    .is_some_and(|p| p.span == pred.span)
                && !used_predicates.borrow().contains(&pred.name)
            {
                check_unused_predicate(env, &used_predicates, pred, errors);
            }
        }
    }
    resolved
}
