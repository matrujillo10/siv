use super::env::{Ty, TypeEnv};
use super::expr::{
    Resolver, Scope, check_literal, check_literal_matches_prim, resolve_exception_guard,
};
use super::names::declare_once;
use crate::error::LangError;
use crate::resolved::{RBinding, RVar, ResolvedRule};
use siv_ir::Span;
use siv_ir::ast::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Rejects direct or mutual recursion in predicates, flagging only predicates that
/// actually lie on a cycle (can reach themselves in 1+ steps).
pub(super) fn check_predicate_cycles(
    predicates: &BTreeMap<String, PredicateDecl>,
    errors: &mut Vec<LangError>,
) {
    fn collect_calls(expr: &Expr, out: &mut Vec<String>) {
        match &expr.kind {
            ExprKind::Or(a, b)
            | ExprKind::And(a, b)
            | ExprKind::Implies(a, b)
            | ExprKind::Arith {
                left: a, right: b, ..
            } => {
                collect_calls(a, out);
                collect_calls(b, out);
            }
            ExprKind::Not(a)
            | ExprKind::Scale { expr: a, .. }
            | ExprKind::ParamScale { expr: a, .. } => collect_calls(a, out),
            ExprKind::Quant { body, .. } => collect_calls(body, out),
            ExprKind::CmpChain { first, rest } => {
                collect_calls(first, out);
                for (_, r) in rest {
                    collect_calls(r, out);
                }
            }
            ExprKind::Count {
                filter: Some(f), ..
            } => {
                collect_calls(f, out);
            }
            ExprKind::Aggregate { value, filter, .. } => {
                collect_calls(value, out);
                if let Some(f) = filter {
                    collect_calls(f, out);
                }
            }
            ExprKind::Call { callee, args } => {
                out.push(callee.as_dotted());
                for a in args {
                    collect_calls(&a.value, out);
                }
            }
            ExprKind::MethodCall { args, .. } => {
                for a in args {
                    collect_calls(&a.value, out);
                }
            }
            _ => {}
        }
    }

    let mut graph: HashMap<&str, Vec<String>> = HashMap::new();
    for (name, pred) in predicates {
        let mut calls = Vec::new();
        collect_calls(&pred.body, &mut calls);
        graph.insert(name.as_str(), calls);
    }

    fn can_reach<'a>(
        cur: &'a str,
        target: &'a str,
        graph: &HashMap<&'a str, Vec<String>>,
        visited: &mut HashSet<&'a str>,
    ) -> bool {
        let Some(neighbors) = graph.get(cur) else {
            return false;
        };
        for n in neighbors {
            if n == target {
                return true;
            }
            if let Some((&k, _)) = graph.get_key_value(n.as_str())
                && visited.insert(k)
                && can_reach(k, target, graph, visited)
            {
                return true;
            }
        }
        false
    }

    for (name, pred) in predicates {
        let mut visited = HashSet::new();
        if can_reach(name.as_str(), name.as_str(), &graph, &mut visited) {
            errors.push(LangError::Type {
                span: pred.span.clone(),
                message: format!("recursive predicate '{name}' is forbidden in .siv"),
            });
        }
    }
}

/// Scope-independent checks of a predicate declaration (name and parameters). A predicate body
/// is resolved where the predicate is *called*, in the caller's metamodels, so names inside it
/// are checked by [`check_rule`] at each use; see [`check_unused_predicate`] for predicates that
/// are never called.
pub(super) fn check_predicate_decl(pred: &PredicateDecl, errors: &mut Vec<LangError>) {
    if siv_ir::ir::CoreCmpOp::text_predicate(&pred.name).is_some() {
        errors.push(LangError::Type {
            span: pred.span.clone(),
            message: format!(
                "'{}' is a built-in text predicate. Rename this predicate",
                pred.name
            ),
        });
    }
    let mut param_spans: HashMap<String, Span> = HashMap::new();
    for p in &pred.params {
        if let Some(first) = declare_once(&mut param_spans, &p.name, &p.span) {
            errors.push(LangError::Type {
                span: p.span.clone(),
                message: format!(
                    "duplicate parameter '{}' in predicate '{}' (first declared at {first})",
                    p.name, pred.name
                ),
            });
        }
    }
    if super::expr::is_temporal_predicate(&pred.name) {
        errors.push(LangError::Type {
            span: pred.span.clone(),
            message: format!(
                "'{}' is a built-in temporal predicate. Rename this predicate and its calls",
                pred.name
            ),
        });
    }
}

/// Checks the body of a predicate that no rule (or other used predicate) calls.
///
/// With no call site there is no caller scope, so the body must resolve in *some* scope that makes
/// sense: every metamodel at once (the historical behaviour) or, failing that, any single
/// metamodel. Only when none works is the error of the all-metamodels attempt reported. A
/// predicate that is called is checked at its call sites instead and is never reported here.
pub(super) fn check_unused_predicate(
    env: &TypeEnv,
    used: &RefCell<BTreeSet<String>>,
    pred: &PredicateDecl,
    errors: &mut Vec<LangError>,
) {
    let attempt = |active: &[String]| -> std::result::Result<(), LangError> {
        let resolver = Resolver::new(env, used);
        let mut scope = Scope::new(active);
        for p in &pred.params {
            if let Some(ty) = super::expr::predicate_scalar(&p.ty) {
                scope.bind_param(&p.name, ty);
            } else {
                let canon = env.resolve_entity_or_subset(active, &p.ty)?;
                scope.bind_var(&p.name, resolver.fresh_var(), canon);
            }
        }
        let t = resolver.expr(&scope, &pred.body)?;
        if t.ty != Ty::Prim(PrimType::Bool) {
            return Err(LangError::Type {
                span: pred.body.span.clone(),
                message: format!("predicate '{}' must return Bool, found {}", pred.name, t.ty),
            });
        }
        Ok(())
    };
    let all: Vec<String> = Vec::new();
    let Err(all_err) = attempt(&all) else {
        return;
    };
    for name in env.metamodels.keys() {
        if attempt(std::slice::from_ref(name)).is_ok() {
            return;
        }
    }
    errors.push(all_err);
}

/// Type-checks one rule and resolves every name in it. Returns the resolved rule when the rule
/// is free of errors.
pub(super) fn check_rule(
    env: &TypeEnv,
    used: &RefCell<BTreeSet<String>>,
    rule: &RuleDecl,
    errors: &mut Vec<LangError>,
) -> Option<ResolvedRule> {
    let before = errors.len();
    let mut active = Vec::new();
    let mut all_known = true;
    for mm in &rule.metamodels {
        let name = mm.as_dotted();
        if !env.metamodels.contains_key(&name) {
            all_known = false;
            errors.push(LangError::Type {
                span: mm.span.clone(),
                message: format!("unknown metamodel '{name}'"),
            });
        } else if !active.contains(&name) {
            active.push(name);
        }
    }
    if !all_known {
        return None;
    }

    let resolver = Resolver::new(env, used);
    let mut scope = Scope::new(&active);
    scope.temporal = rule.temporal;
    if rule.temporal && rule.allow_baseline {
        errors.push(LangError::Type {
            span: rule.span.clone(),
            message: "a temporal rule cannot declare `allow baseline`. A standing waiver would outlive the change it was meant to cover".into(),
        });
    }
    let mut for_vars = Vec::new();
    // Parameters and invariant variables share one scope, so they share one name table.
    let mut scope_spans: HashMap<String, Span> = HashMap::new();
    for p in &rule.params {
        if let Some(default) = &p.default
            && let Err(e) = check_literal_matches_prim(default, p.ty, &p.span)
        {
            errors.push(e);
        }
        if let Some(first) = declare_once(&mut scope_spans, &p.name, &p.span) {
            errors.push(LangError::Type {
                span: p.span.clone(),
                message: format!(
                    "duplicate parameter '{}' in rule '{}' (first declared at {first})",
                    p.name,
                    rule.name.as_dotted()
                ),
            });
            continue;
        }
        scope.bind_param(&p.name, p.ty);
    }

    for v in &rule.invariant.vars {
        if let Some(first) = declare_once(&mut scope_spans, &v.name, &v.span) {
            errors.push(LangError::Type {
                span: v.span.clone(),
                message: format!(
                    "duplicate variable '{}' in invariant of rule '{}' (a parameter or earlier variable with this name was declared at {first})",
                    v.name,
                    rule.name.as_dotted()
                ),
            });
            continue;
        }
        match scope.domain(env, &v.ty) {
            Ok(canon) => {
                let id = resolver.fresh_var();
                scope.bind_domain(&v.name, id, &canon);
                for_vars.push(RBinding {
                    var: RVar {
                        id,
                        name: v.name.clone(),
                    },
                    ty: canon,
                });
            }
            Err(e) => errors.push(e),
        }
    }

    if let Some(limit) = &rule.baseline_limit {
        let field = for_vars
            .iter()
            .find(|binding| binding.var.name == limit.variable)
            .and_then(|binding| env.entity_fields.get(&binding.ty))
            .and_then(|fields| fields.get(&limit.field));
        if !field.is_some_and(|f| !f.optional && f.ty == Ty::Prim(PrimType::Int)) {
            errors.push(LangError::Type {
                span: rule.span.clone(),
                message: format!("baseline condition `{}` requires a non-optional Int field of a top-level `for` variable",limit.path()),
            });
        }
    }

    let when = match &rule.invariant.when {
        Some(when_expr) => match resolver.expr(&scope, when_expr) {
            Ok(t) if t.ty == Ty::Prim(PrimType::Bool) => {
                scope.assume_presence(when_expr);
                Some(t.into_formula())
            }
            Ok(t) => {
                errors.push(LangError::Type {
                    span: when_expr.span.clone(),
                    message: format!("'when' guard must be Bool, found {}", t.ty),
                });
                None
            }
            Err(e) => {
                errors.push(e);
                None
            }
        },
        None => None,
    };

    let body = match resolver.expr(&scope, &rule.invariant.body) {
        Ok(t) if t.ty == Ty::Prim(PrimType::Bool) => Some(t.into_formula()),
        Ok(t) => {
            errors.push(LangError::Type {
                span: rule.invariant.body.span.clone(),
                message: format!("invariant body must be Bool, found {}", t.ty),
            });
            None
        }
        Err(e) => {
            errors.push(e);
            None
        }
    };

    if errors.len() != before {
        return None;
    }
    Some(ResolvedRule {
        called_predicates: used.borrow().clone(),
        name: rule.name.as_dotted(),
        metamodels: active,
        vars: for_vars,
        when,
        kind: rule.invariant.kind,
        body: body?,
    })
}

pub(super) fn check_ruleset(env: &TypeEnv, rs: &RulesetDecl, errors: &mut Vec<LangError>) {
    let mut used_rules: HashMap<String, Span> = HashMap::new();
    for u in &rs.uses {
        let rname = u.rule.as_dotted();
        if let Some(first) = declare_once(&mut used_rules, &rname, &u.span) {
            errors.push(LangError::Type {
                span: u.span.clone(),
                message: format!(
                    "duplicate 'use {rname}' in ruleset '{}' (first used at {first})",
                    rs.name
                ),
            });
            continue;
        }
        let Some(sig) = env.rules.get(&rname) else {
            errors.push(LangError::Type {
                span: u.rule.span.clone(),
                message: format!("unknown rule '{rname}' in ruleset '{}'", rs.name),
            });
            continue;
        };
        let mut provided = HashSet::new();
        for (arg_name, arg_lit, arg_span) in &u.args {
            if !provided.insert(arg_name.clone()) {
                errors.push(LangError::Type {
                    span: arg_span.clone(),
                    message: format!("duplicate argument '{arg_name}' for rule '{rname}'"),
                });
                continue;
            }
            let Some(param) = sig.params.iter().find(|p| &p.name == arg_name) else {
                errors.push(LangError::Type {
                    span: arg_span.clone(),
                    message: format!("rule '{rname}' has no parameter '{arg_name}'"),
                });
                continue;
            };
            if let Err(e) = check_literal_matches_prim(arg_lit, param.ty, arg_span) {
                errors.push(match e {
                    LangError::Type { span, message } => LangError::Type {
                        span,
                        message: format!(
                            "argument '{arg_name}' of rule '{rname}' is invalid: {message}"
                        ),
                    },
                    other => other,
                });
            }
        }
        for p in &sig.params {
            if p.default.is_none() && !provided.contains(&p.name) {
                errors.push(LangError::Type {
                    span: u.span.clone(),
                    message: format!("rule '{rname}' is missing required parameter '{}'", p.name),
                });
            }
        }
    }
}

pub(super) fn check_binder(env: &TypeEnv, binder: &BinderDecl, errors: &mut Vec<LangError>) {
    let all_mms: Vec<String> = Vec::new();
    for item in &binder.items {
        match item {
            BinderItem::Bind(b) => {
                let mut target_canons = Vec::new();
                for target in &b.targets {
                    match env.resolve_entity_or_subset(&all_mms, target) {
                        Ok(canon) => target_canons.push(canon),
                        Err(e) => errors.push(e),
                    }
                }
                if let Some(ref filter) = b.filter {
                    let src_canon = env.resolve_entity_or_subset(&all_mms, &b.source_type).ok();
                    check_binder_filter_expr(
                        env,
                        filter,
                        src_canon.as_deref(),
                        &target_canons,
                        errors,
                    );
                }
            }
            BinderItem::Override(ov) => {
                check_binder_filter_expr(env, &ov.exclude_where, None, &[], errors);
            }
            BinderItem::BindRelation(br) => {
                for target in &br.targets {
                    if let Err(e) = env.resolve_relation_by_qual(target) {
                        errors.push(e);
                    }
                }
            }
            BinderItem::Import(_) | BinderItem::Unclassified(_) => {}
        }
    }
}

/// Validates a `binder` `where` / `override` `exclude where` / exception `where` filter at
/// compile time: it must only use constructs the filter evaluator implements (see
/// [`super::filter`]), and its enum references (and attribute-vs-enum compatibility when field
/// types are known) must be valid.
pub(super) fn check_binder_filter_expr(
    env: &TypeEnv,
    expr: &Expr,
    src_canon: Option<&str>,
    target_canons: &[String],
    errors: &mut Vec<LangError>,
) {
    errors.extend(super::filter::filter_shape_errors(expr));
    check_filter_enum_refs(env, expr, src_canon, target_canons, errors);
}

fn check_filter_enum_refs(
    env: &TypeEnv,
    expr: &Expr,
    src_canon: Option<&str>,
    target_canons: &[String],
    errors: &mut Vec<LangError>,
) {
    match &expr.kind {
        ExprKind::Or(a, b) | ExprKind::And(a, b) => {
            check_filter_enum_refs(env, a, src_canon, target_canons, errors);
            check_filter_enum_refs(env, b, src_canon, target_canons, errors);
        }
        ExprKind::Not(a)
        | ExprKind::Scale { expr: a, .. }
        | ExprKind::ParamScale { expr: a, .. } => {
            check_filter_enum_refs(env, a, src_canon, target_canons, errors);
        }
        ExprKind::Arith { left, right, .. } => {
            check_filter_enum_refs(env, left, src_canon, target_canons, errors);
            check_filter_enum_refs(env, right, src_canon, target_canons, errors);
        }
        ExprKind::CmpChain { first, rest } => {
            check_filter_enum_refs(env, first, src_canon, target_canons, errors);
            let mut prev = first.as_ref();
            for (op, rhs) in rest {
                check_filter_enum_refs(env, rhs, src_canon, target_canons, errors);
                check_binder_cmp_compat(env, *op, prev, rhs, src_canon, target_canons, errors);
                prev = rhs;
            }
        }
        ExprKind::FieldAccess { target, field } => {
            let is_known_enum = env
                .metamodels
                .values()
                .any(|mm| mm.enums.contains_key(target));
            if is_known_enum {
                let qi = siv_ir::ast::QualIdent::new(
                    vec![target.clone(), field.clone()],
                    expr.span.clone(),
                );
                if let Err(e) = resolve_binder_enum_refs(env, &qi) {
                    errors.push(e);
                }
            }
        }
        ExprKind::Literal(Literal::EnumRef(qi)) => {
            if let Err(e) = resolve_binder_enum_refs(env, qi) {
                errors.push(e);
            }
        }
        ExprKind::List(lits) => {
            for lit in lits {
                if let Literal::EnumRef(qi) = lit
                    && let Err(e) = resolve_binder_enum_refs(env, qi)
                {
                    errors.push(e);
                }
            }
        }
        // Constructs outside the filter language are reported by `filter_shape_errors`.
        _ => {}
    }
}

fn resolve_binder_enum_refs(
    env: &TypeEnv,
    qi: &siv_ir::ast::QualIdent,
) -> std::result::Result<Vec<String>, LangError> {
    if let Ok(canon) = env.resolve_enum_variant(&[], qi) {
        return Ok(vec![canon]);
    }
    // If unqualified `Enum.Variant` exists in multiple metamodels, collect ALL matching enums
    // declaring `Variant` so comparison compatibility can accept any matching target field enum.
    if qi.parts.len() == 2 {
        let enum_short = &qi.parts[0];
        let variant = &qi.parts[1];
        let mut with_variant = Vec::new();
        let mut matched_enums = Vec::new();
        for mm in env.metamodels.values() {
            if let Some(ei) = mm.enums.get(enum_short) {
                if ei.variants.contains(variant) {
                    with_variant.push(ei.canonical.clone());
                }
                matched_enums.push(ei.canonical.clone());
            }
        }
        if !with_variant.is_empty() {
            return Ok(with_variant);
        }
        if !matched_enums.is_empty() {
            return Err(LangError::Type {
                span: qi.span.clone(),
                message: format!(
                    "enum '{}' has no variant '{variant}'",
                    matched_enums.join(" / ")
                ),
            });
        }
    }
    Err(LangError::Type {
        span: qi.span.clone(),
        message: format!(
            "unknown enum reference '{}' in binder filter",
            qi.as_dotted()
        ),
    })
}

fn check_binder_cmp_compat(
    env: &TypeEnv,
    op: CmpOp,
    lhs: &Expr,
    rhs: &Expr,
    src_canon: Option<&str>,
    target_canons: &[String],
    errors: &mut Vec<LangError>,
) {
    fn is_known_enum(env: &TypeEnv, name: &str) -> bool {
        env.metamodels
            .values()
            .any(|mm| mm.enums.contains_key(name))
    }
    fn is_compound_bool_formula(e: &Expr) -> bool {
        matches!(
            e.kind,
            ExprKind::Or(..)
                | ExprKind::And(..)
                | ExprKind::Not(_)
                | ExprKind::Has { .. }
                | ExprKind::CmpChain { .. }
        )
    }
    fn field_name<'a>(env: &TypeEnv, e: &'a Expr) -> Option<&'a str> {
        match &e.kind {
            ExprKind::Var(name) => Some(name.as_str()),
            ExprKind::FieldAccess { target, field } if !is_known_enum(env, target) => {
                Some(field.as_str())
            }
            _ => None,
        }
    }
    fn field_display(env: &TypeEnv, e: &Expr) -> Option<(String, String)> {
        match &e.kind {
            ExprKind::Var(name) => Some((name.clone(), format!("x.{name}"))),
            ExprKind::FieldAccess { target, field } if !is_known_enum(env, target) => {
                Some((format!("{target}.{field}"), format!("{target}.{field}")))
            }
            _ => None,
        }
    }
    let enum_ref_tys = |e: &Expr| -> Option<Vec<String>> {
        match &e.kind {
            ExprKind::Literal(Literal::EnumRef(qi)) => resolve_binder_enum_refs(env, qi).ok(),
            ExprKind::FieldAccess { target, field } if is_known_enum(env, target) => {
                let qi = siv_ir::ast::QualIdent::new(
                    vec![target.clone(), field.clone()],
                    e.span.clone(),
                );
                resolve_binder_enum_refs(env, &qi).ok()
            }
            _ => None,
        }
    };

    let candidate_types: Vec<&str> = src_canon
        .into_iter()
        .chain(target_canons.iter().map(String::as_str))
        .collect();

    if matches!(op, CmpOp::Eq | CmpOp::Ne) {
        let opt_bool_side = if is_compound_bool_formula(rhs) {
            Some(lhs)
        } else if is_compound_bool_formula(lhs) {
            Some(rhs)
        } else {
            None
        };
        if let Some(attr_expr) = opt_bool_side
            && let Some(fname) = field_name(env, attr_expr)
            && candidate_types.iter().any(|ct| {
                env.field_info(ct, fname)
                    .is_some_and(|fi| fi.optional && fi.ty == Ty::Prim(PrimType::Bool))
            })
            && let Some((display, has_arg)) = field_display(env, attr_expr)
        {
            errors.push(LangError::Type {
                span: lhs.span.merge(&rhs.span),
                message: format!(
                    "cannot compare optional Bool field '{display}' directly with a boolean expression; guard with 'has({has_arg})' or compare against a Bool literal or parameter"
                ),
            });
            return;
        }
    }

    let check_field_vs_enum =
        |fname: &str, enum_canons: &[String], span: siv_ir::Span, errors: &mut Vec<LangError>| {
            let known_tys: Vec<&Ty> = candidate_types
                .iter()
                .filter_map(|ct| env.field_info(ct, fname).map(|fi| &fi.ty))
                .collect();
            if !known_tys.is_empty()
                && !known_tys
                    .iter()
                    .any(|ty| matches!(ty, Ty::Enum(c) if enum_canons.iter().any(|ec| ec == c)))
            {
                errors.push(LangError::Type {
                    span,
                    message: format!(
                        "cannot compare field '{fname}' ({}) with enum '{}' in binder filter",
                        known_tys[0],
                        enum_canons.join(" / ")
                    ),
                });
            }
        };

    if let (Some(f), ExprKind::List(lits)) = (field_name(env, lhs), &rhs.kind) {
        let span = lhs.span.merge(&rhs.span);
        for lit in lits {
            if let Literal::EnumRef(qi) = lit
                && let Ok(ecs) = resolve_binder_enum_refs(env, qi)
            {
                check_field_vs_enum(f, &ecs, span.clone(), errors);
            }
        }
        return;
    }

    let (fname, enum_canons, span) =
        if let (Some(f), Some(ecs)) = (field_name(env, lhs), enum_ref_tys(rhs)) {
            (f, ecs, lhs.span.merge(&rhs.span))
        } else if let (Some(ecs), Some(f)) = (enum_ref_tys(lhs), field_name(env, rhs)) {
            (f, ecs, lhs.span.merge(&rhs.span))
        } else {
            return;
        };

    check_field_vs_enum(fname, &enum_canons, span, errors);
}

/// A `bind` item as addressed from `exceptions`: by `<binder>.<label>`, by bare `<label>`, or by
/// source type (optionally with the binding's exact `where` filter). Mirrors the matching the
/// model merger performs when it attaches exceptions to bound classes.
pub(super) struct BindingInfo<'a> {
    qualified_name: Option<String>,
    label: Option<&'a str>,
    source_type: String,
    filter_key: Option<String>,
    targets: &'a [QualIdent],
}

impl<'a> BindingInfo<'a> {
    pub(super) fn from_binder(binder: &'a BinderDecl) -> impl Iterator<Item = BindingInfo<'a>> {
        binder.items.iter().filter_map(move |item| match item {
            BinderItem::Bind(b) => Some(BindingInfo {
                qualified_name: b.label.as_ref().map(|l| format!("{}.{l}", binder.name)),
                label: b.label.as_deref(),
                source_type: b.source_type.as_dotted(),
                filter_key: b.filter.as_ref().map(Expr::structural_key),
                targets: &b.targets,
            }),
            _ => None,
        })
    }
}

enum BindingMatch<'b, 'a> {
    Found(&'b BindingInfo<'a>),
    NotFound,
    AmbiguousLabelAndSource,
    AmbiguousShortLabel,
}

/// Finds the binding an `except ... for <target> [where <filter>]` refers to. Matches the
/// model merger's rules: without a filter, checks exact `<binder>.<label>`, then rejects
/// collisions between short labels and unfiltered source types or between multiple identical
/// short labels; with a filter, both source type and filter must match exactly.
fn find_binding<'b, 'a>(
    bindings: &'b [BindingInfo<'a>],
    target: &str,
    filter_key: Option<&str>,
) -> BindingMatch<'b, 'a> {
    match filter_key {
        None => {
            if let Some(exact) = bindings
                .iter()
                .find(|b| b.qualified_name.as_deref() == Some(target))
            {
                return BindingMatch::Found(exact);
            }
            let by_short: Vec<&BindingInfo<'a>> = bindings
                .iter()
                .filter(|b| b.label == Some(target))
                .collect();
            let by_source: Vec<&BindingInfo<'a>> = bindings
                .iter()
                .filter(|b| b.source_type == target && b.filter_key.is_none())
                .collect();
            if !by_short.is_empty() && !by_source.is_empty() {
                BindingMatch::AmbiguousLabelAndSource
            } else if by_short.len() == 1 {
                BindingMatch::Found(by_short[0])
            } else if by_short.len() > 1 {
                BindingMatch::AmbiguousShortLabel
            } else {
                match by_source.into_iter().next() {
                    Some(b) => BindingMatch::Found(b),
                    None => BindingMatch::NotFound,
                }
            }
        }
        Some(key) => match bindings
            .iter()
            .find(|b| b.source_type == target && b.filter_key.as_deref() == Some(key))
        {
            Some(b) => BindingMatch::Found(b),
            None => BindingMatch::NotFound,
        },
    }
}

pub(super) fn check_exceptions(
    env: &TypeEnv,
    excs: &ExceptionsDecl,
    rule_decls: &HashMap<String, &RuleDecl>,
    bindings: &[BindingInfo<'_>],
    errors: &mut Vec<LangError>,
) {
    for item in &excs.items {
        let rname = item.rule.as_dotted();
        let Some(sig) = env.rules.get(&rname) else {
            errors.push(LangError::Type {
                span: item.rule.span.clone(),
                message: format!("exception references unknown rule '{rname}'"),
            });
            continue;
        };
        // Both fingerprint and predicate exemptions outlive the comparison.
        // Neither can safely exempt a change relative to a moving predecessor.
        if sig.temporal {
            errors.push(LangError::Type {
                span: item.rule.span.clone(),
                message: format!("exception cannot target temporal rule '{rname}'. An exemption would survive the change it was intended to cover"),
            });
            continue;
        }
        // A fingerprint names a concrete observation. It has no formula to typecheck.
        if item.fingerprint.is_some() {
            continue;
        }
        if sig.is_opaque {
            errors.push(LangError::Type {
                span: item.rule.span.clone(),
                message: format!(
                    "exception targets opaque rule '{rname}': opaque rules have no formula in .siv, so there is nothing to except (they are checked by their own back-end)"
                ),
            });
            continue;
        }
        if let Some(rule) = rule_decls.get(&rname) {
            check_exception_item(env, item, rule, bindings, errors);
        }
    }
}

/// Checks one `except` item in the scope of the rule it targets: the binding must exist, the
/// binding's targets must line up with one of the rule's `for` variables, and the `where` filter
/// and `when` guard must typecheck against the binding's target types.
fn check_exception_item(
    env: &TypeEnv,
    item: &ExceptItem,
    rule: &RuleDecl,
    bindings: &[BindingInfo<'_>],
    errors: &mut Vec<LangError>,
) {
    let rname = rule.name.as_dotted();
    let src_ty = item.source_type.as_dotted();
    let filter_key = item.source_filter.as_ref().map(Expr::structural_key);
    let binding = match find_binding(bindings, &src_ty, filter_key.as_deref()) {
        BindingMatch::Found(b) => b,
        BindingMatch::AmbiguousLabelAndSource => {
            errors.push(LangError::Type {
                span: item.source_type.span.clone(),
                message: format!(
                    "exception for rule '{rname}' target '{src_ty}' is ambiguous between a binding label and source type '{src_ty}'; use a qualified binding name"
                ),
            });
            return;
        }
        BindingMatch::AmbiguousShortLabel => {
            errors.push(LangError::Type {
                span: item.source_type.span.clone(),
                message: format!(
                    "exception for rule '{rname}' references ambiguous binding name '{src_ty}'; use a qualified binding name"
                ),
            });
            return;
        }
        BindingMatch::NotFound => {
            let mut named: Vec<&str> = bindings
                .iter()
                .filter_map(|b| b.qualified_name.as_deref())
                .collect();
            named.sort_unstable();
            named.dedup();
            let known = if named.is_empty() {
                String::new()
            } else {
                format!("; named bindings: {}", named.join(", "))
            };
            errors.push(LangError::Type {
                span: item.source_type.span.clone(),
                message: format!(
                    "exception for rule '{rname}' targets '{src_ty}'{} which does not match any binding (reference a binding by its label, e.g. `for <label>`, or by source type together with the binding's exact `where` filter){known}",
                    if item.source_filter.is_some() {
                        " with a `where` filter"
                    } else {
                        ""
                    }
                ),
            });
            return;
        }
    };

    let any_mm: Vec<String> = Vec::new();
    let mut target_canons = Vec::with_capacity(binding.targets.len());
    for t in binding.targets {
        // Unresolvable binding targets are reported when the binder itself is checked.
        match env.resolve_entity_or_subset(&any_mm, t) {
            Ok(canon) => target_canons.push(canon),
            Err(_) => return,
        }
    }

    if let Some(filter) = &item.source_filter {
        let src_canon = env
            .resolve_entity_or_subset(&any_mm, &item.source_type)
            .ok();
        check_binder_filter_expr(env, filter, src_canon.as_deref(), &target_canons, errors);
    }

    // Scope of the rule: its `for` variables, typed in its own `on` metamodels. Problems with
    // the rule itself are reported when the rule is checked.
    let active: Vec<String> = rule.metamodels.iter().map(|m| m.as_dotted()).collect();
    if active.iter().any(|m| !env.metamodels.contains_key(m)) {
        return;
    }
    let for_vars: Vec<(&str, String)> = rule
        .invariant
        .vars
        .iter()
        .filter_map(|v| {
            env.resolve_entity_or_subset(&active, &v.ty)
                .ok()
                .map(|canon| (v.name.as_str(), canon))
        })
        .collect();
    let Some(target_var) = match_exception_target(
        env,
        for_vars.iter().map(|(n, t)| (*n, t.as_str())),
        &target_canons,
    ) else {
        let vars = for_vars
            .iter()
            .map(|(n, t)| format!("{n}: {t}"))
            .collect::<Vec<_>>()
            .join(", ");
        errors.push(LangError::Type {
            span: item.source_type.span.clone(),
            message: format!(
                "exception for rule '{rname}' on binding '{src_ty}' (bound to {}) does not match any quantified variable of '{rname}' (variables: {})",
                target_canons.join(", "),
                if vars.is_empty() { "none" } else { &vars }
            ),
        });
        return;
    };

    // The guard is resolved by the same resolver lowering consumes (`resolve_exception_guard`).
    if let Some(when) = &item.when
        && let Err(e) = resolve_exception_guard(env, target_var, &target_canons, when)
    {
        errors.push(e);
    }
}

/// The name of the rule's `for` variable an exception on a binding with `targets` applies to:
/// the first variable whose type is a sub- or supertype of one of the binding's targets.
///
/// Shared by the typechecker (static validation) and the model merger (attachment), so both
/// always pick the same variable.
pub fn match_exception_target<'a>(
    env: &TypeEnv,
    for_vars: impl IntoIterator<Item = (&'a str, &'a str)>,
    targets: &[String],
) -> Option<&'a str> {
    for_vars
        .into_iter()
        .find(|(_, vty)| {
            targets
                .iter()
                .any(|bt| env.is_subtype(bt, vty) || env.is_subtype(vty, bt))
        })
        .map(|(name, _)| name)
}

pub(super) fn check_scenario(env: &TypeEnv, sc: &ScenarioDecl, errors: &mut Vec<LangError>) {
    if let ScenarioExpect::Rules(expectations) = &sc.expect {
        for (rule, _) in expectations {
            if !env.rules.contains_key(&rule.as_dotted()) {
                errors.push(LangError::Type {
                    span: rule.span.clone(),
                    message: format!(
                        "unknown rule '{rule}' in scenario '{}' expectations",
                        sc.name
                    ),
                });
            }
        }
    }
    let mut active = Vec::new();
    let mut all_known = true;
    for mm in &sc.metamodels {
        let name = mm.as_dotted();
        if !env.metamodels.contains_key(&name) {
            all_known = false;
            errors.push(LangError::Type {
                span: mm.span.clone(),
                message: format!("unknown metamodel '{name}' in scenario '{}'", sc.name),
            });
        } else if !active.contains(&name) {
            active.push(name);
        }
    }
    if !all_known {
        return;
    }

    let current = check_snapshot(env, sc, &active, &sc.items, errors);
    let Some(history) = &sc.temporal else {
        return;
    };
    let old = check_snapshot(env, sc, &active, &history.previous, errors);
    let mut used_current = HashSet::new();
    let mut used_old = HashSet::new();
    for pair in &history.pairs {
        let issue = match (current.get(&pair.current), old.get(&pair.previous)) {
            (None, _) => Some("unknown current instance"),
            (_, None) => Some("unknown previous instance"),
            (Some(a), Some(b))
                if env.root_entity.get(a).unwrap_or(a) != env.root_entity.get(b).unwrap_or(b) =>
            {
                Some("different base types")
            }
            _ if !used_current.insert(&pair.current) || !used_old.insert(&pair.previous) => {
                Some("duplicate correspondence")
            }
            _ => None,
        };
        if let Some(detail) = issue {
            errors.push(LangError::Type {
                span: pair.span.clone(),
                message: format!(
                    "invalid pair '{}' with '{}' in scenario '{}': {detail}",
                    pair.current, pair.previous, sc.name
                ),
            });
        }
    }
}

fn check_snapshot(
    env: &TypeEnv,
    sc: &ScenarioDecl,
    active: &[String],
    items: &[ScenarioItem],
    errors: &mut Vec<LangError>,
) -> HashMap<String, String> {
    let mut instances: HashMap<String, String> = HashMap::new();
    for item in items {
        if let ScenarioItem::Instance(inst) = item {
            if instances.contains_key(&inst.name) {
                errors.push(LangError::Type {
                    span: inst.span.clone(),
                    message: format!(
                        "duplicate instance '{}' in scenario '{}'",
                        inst.name, sc.name
                    ),
                });
                continue;
            }
            match env.resolve_entity_or_subset(active, &inst.ty) {
                Ok(canon) => {
                    if let Some(fields) = env.entity_fields.get(&canon) {
                        let mut provided = HashSet::new();
                        let mut field_spans: HashMap<String, Span> = HashMap::new();
                        for (fname, flit, fspan) in &inst.fields {
                            if let Some(first) = declare_once(&mut field_spans, fname, fspan) {
                                errors.push(LangError::Type {
                                    span: fspan.clone(),
                                    message: format!(
                                        "duplicate field '{fname}' in instance '{}' of scenario '{}' (first set at {first})",
                                        inst.name, sc.name
                                    ),
                                });
                                continue;
                            }
                            provided.insert(fname.as_str());
                            let Some(expected_field) = fields.get(fname) else {
                                errors.push(LangError::Type {
                                    span: fspan.clone(),
                                    message: format!(
                                        "type '{canon}' has no field '{fname}' in scenario '{}'",
                                        sc.name
                                    ),
                                });
                                continue;
                            };
                            match check_literal(env, active, flit, fspan) {
                                Ok(actual_ty) if actual_ty == expected_field.ty => {}
                                Ok(actual_ty) => errors.push(LangError::Type {
                                    span: fspan.clone(),
                                    message: format!(
                                        "field '{fname}' expects {}, found {actual_ty}",
                                        expected_field.ty
                                    ),
                                }),
                                Err(e) => errors.push(e),
                            }
                        }
                        for (fname, finfo) in fields {
                            if !finfo.optional && !provided.contains(fname.as_str()) {
                                errors.push(LangError::Type {
                                    span: inst.span.clone(),
                                    message: format!(
                                        "instance '{}' of type '{canon}' in scenario '{}' is missing required field '{fname}' ({})",
                                        inst.name, sc.name, finfo.ty
                                    ),
                                });
                            }
                        }
                    }
                    instances.insert(inst.name.clone(), canon);
                }
                Err(e) => errors.push(e),
            }
        }
    }

    for item in items {
        if let ScenarioItem::RelFact(rf) = item {
            let Some(recv_canon) = instances.get(&rf.receiver) else {
                errors.push(LangError::Type {
                    span: rf.span.clone(),
                    message: format!(
                        "undeclared instance '{}' in scenario '{}'",
                        rf.receiver, sc.name
                    ),
                });
                continue;
            };
            match env.find_relation_for_receiver(active, recv_canon, &rf.relation, &rf.span) {
                Ok(rel) => {
                    if rf.args.len() != rel.params.len() {
                        errors.push(LangError::Type {
                            span: rf.span.clone(),
                            message: format!(
                                "relation '{}' expects {} argument(s), found {}",
                                rel.canonical,
                                rel.params.len(),
                                rf.args.len()
                            ),
                        });
                        continue;
                    }
                    for (arg_name, expected_canon) in rf.args.iter().zip(rel.params.iter()) {
                        match instances.get(arg_name) {
                            Some(actual_canon) if env.is_subtype(actual_canon, expected_canon) => {}
                            Some(actual_canon) => errors.push(LangError::Type {
                                span: rf.span.clone(),
                                message: format!(
                                    "relation '{}' expects argument of type '{expected_canon}', found '{actual_canon}'",
                                    rel.canonical
                                ),
                            }),
                            None => errors.push(LangError::Type {
                                span: rf.span.clone(),
                                message: format!(
                                    "undeclared instance '{arg_name}' in scenario '{}'",
                                    sc.name
                                ),
                            }),
                        }
                    }
                }
                Err(e) => errors.push(e),
            }
        }
    }
    instances
}
