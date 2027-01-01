//! Resolve raw selectors against each active producer independently. A project's
//! rule vocabulary describes projection targets, not the names a producer emits.

use crate::{LoadedExtractor, PkgError, Result};
use siv_ir::Span;
use siv_ir::ast::{CmpOp, Expr, ExprKind, Literal, PrimType};
use siv_ir::ir::ResolvedBinder;
use siv_ir::manifest::RuntimeManifest;
use siv_lang::{LangError, TypeEnv};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct BoundSource {
    pub alias: String,
    pub extractor_id: String,
    pub manual: bool,
    /// Canonical name inside this producer's schema, without the alias.
    pub name: String,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct BindingSources {
    /// Keys are the flattened selectors, including unclassified policies.
    pub entities: BTreeMap<String, BoundSource>,
    /// Only raw inputs. Implications between model relations have no producer qualifier.
    pub relations: BTreeMap<String, BoundSource>,
}

struct Producer<'a> {
    alias: &'a str,
    id: &'a str,
    manual: bool,
    schema: &'a TypeEnv,
}

fn invalid(span: &Span, message: String) -> LangError {
    LangError::Type {
        span: span.clone(),
        message,
    }
}

impl BindingSources {
    pub(crate) fn resolve(
        binder: &ResolvedBinder,
        model: &TypeEnv,
        runtime: &RuntimeManifest,
        extractors: &BTreeMap<String, LoadedExtractor>,
        manual: &BTreeMap<String, Arc<TypeEnv>>,
    ) -> Result<Self> {
        let producers: Vec<_> = extractors
            .iter()
            .filter(|(alias, _)| runtime.extractors.contains_key(*alias))
            .map(|(alias, ext)| Producer {
                alias,
                id: &ext.manifest.package.name,
                manual: false,
                schema: &ext.schema,
            })
            .chain(manual.iter().map(|(id, schema)| Producer {
                alias: id,
                id,
                manual: true,
                schema,
            }))
            .collect();
        // Keep imported presets portable. Project pins use the exact raw selector
        // as written and never redirect an explicitly qualified binding.
        let mut used = std::collections::BTreeSet::new();
        let mut select = |selector: &str, span: &Span, relation: bool| {
            let pin = runtime.binding_sources.get(selector);
            if let Some(alias) = pin {
                if selector.split('.').count() != if relation { 3 } else { 2 } || alias.is_empty() {
                    return Err(PkgError::ProducerBinding(format!(
                        "siv/runtime.toml [binding_sources] requires a canonical unqualified name and producer alias for '{selector}'"
                    )));
                }
                used.insert(selector.to_owned());
            }
            resolve(
                &producers,
                selector,
                span,
                relation,
                pin.map(String::as_str),
            )
            .map_err(|e| PkgError::ProducerBinding(e.to_string()))
        };
        let mut sources = Self::default();
        // Flattening checks selectors as written. Qualification and short names
        // introduce alternate spellings of the same producer and canonical type.
        let mut selectors = BTreeMap::new();
        for binding in &binder.bindings {
            let (source, schema) = select(&binding.source_type, &binding.defined_in, false)?;
            let key = (
                source.clone(),
                binding.filter.as_ref().map(Expr::structural_key),
            );
            if let Some(first) = selectors.insert(key, binding.defined_in.clone()) {
                return Err(PkgError::BinderConflict {
                    message: format!(
                        "conflicting binding for '{}' from producer '{}'. Remove the duplicate or combine distinct targets with `as A, B`. Check references to named bindings before combining",
                        source.name, source.alias
                    ),
                    first,
                    second: binding.defined_in.clone(),
                });
            }
            for filter in binding
                .filter
                .iter()
                .chain(binding.exclusions.iter().map(|x| &x.exclude_where))
            {
                check_fields(model, schema, &source, filter)?;
            }
            sources.entities.insert(binding.source_type.clone(), source);
        }
        let mut policies = BTreeMap::new();
        for policy in &binder.unclassified_policies {
            let (source, _) = select(&policy.source_type, &policy.defined_in, false)?;
            if let Some(first) = policies.insert(source.clone(), policy) {
                return Err(PkgError::BinderConflict {
                    message: format!(
                        "duplicate unclassified policy for '{}' from producer '{}'",
                        source.name, source.alias
                    ),
                    first: first.defined_in.clone(),
                    second: policy.defined_in.clone(),
                });
            }
            sources.entities.insert(policy.source_type.clone(), source);
        }
        for binding in &binder.relation_bindings {
            let name = &binding.source_relation;
            let mut declared = model
                .metamodels
                .values()
                .flat_map(|m| &m.relations)
                .filter(|r| r.matches_name(name));
            if declared.next().is_some() {
                if declared.next().is_some() {
                    return Err(invalid(&binding.defined_in,
                        format!("ambiguous model relation '{name}', qualify as Metamodel.Receiver.relation")).into());
                }
                continue;
            }
            let (source, _) = select(name, &binding.defined_in, true)?;
            sources.relations.insert(name.clone(), source);
        }
        if let Some(key) = runtime.binding_sources.keys().find(|k| !used.contains(*k)) {
            return Err(PkgError::ProducerBinding(format!(
                "siv/runtime.toml [binding_sources] '{key}' does not match an unqualified raw selector"
            )));
        }
        Ok(sources)
    }
}

// A producer prefix always precedes a fully qualified source. Splitting from
// the right lets a quoted alias contain dots (for example "api.v2".raw.Item).
fn resolve<'a>(
    producers: &[Producer<'a>],
    selector: &str,
    span: &Span,
    relation: bool,
    pin: Option<&str>,
) -> Result<(BoundSource, &'a TypeEnv)> {
    let kind = if relation { "relation" } else { "entity" };
    let split = selector
        .rmatch_indices('.')
        .nth(if relation { 2 } else { 1 });
    let (alias, raw) = split.map_or((None, selector), |(i, _)| {
        (Some(&selector[..i]), &selector[i + 1..])
    });
    let alias = alias.or(pin);
    let mut matches = Vec::new();
    let mut examples = Vec::new();
    for producer in producers {
        if alias.is_some_and(|a| a != producer.alias) {
            continue;
        }
        let mut consider = |name: &str| {
            if examples.len() < 6 {
                examples.push(format!("{:?}.{name}", producer.alias));
            }
            if name == raw
                || (alias.is_none()
                    && name
                        .strip_suffix(raw)
                        .is_some_and(|prefix| prefix.ends_with('.')))
            {
                matches.push((
                    BoundSource {
                        alias: producer.alias.to_owned(),
                        extractor_id: producer.id.to_owned(),
                        manual: producer.manual,
                        name: name.to_owned(),
                    },
                    producer.schema,
                ));
            }
        };
        if relation {
            for rel in producer
                .schema
                .metamodels
                .values()
                .flat_map(|m| &m.relations)
            {
                consider(&rel.canonical);
            }
        } else {
            for name in producer.schema.entity_fields.keys() {
                consider(name);
            }
        }
    }
    match matches.len() {
        1 => Ok(matches.pop().unwrap()),
        0 => {
            let hint = if let Some(alias) = alias
                && !producers.is_empty()
                && !producers.iter().any(|p| p.alias == alias)
            {
                let active = producers
                    .iter()
                    .take(6)
                    .map(|p| format!("{:?}", p.alias))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("unknown producer '{alias}'. Active aliases include {active}")
            } else if examples.is_empty() {
                "check active extractors in siv/runtime.toml or provide siv/ingest/<producer>.siv (default: siv/ingest/manual.siv)"
                    .to_owned()
            } else {
                format!("declared sources include {}", examples.join(", "))
            };
            Err(invalid(
                span,
                format!(
                    "unknown {kind} source '{selector}'{}: {hint}",
                    pin.map(|p| format!(" pinned to '{p}' by siv/runtime.toml"))
                        .unwrap_or_default()
                ),
            )
            .into())
        }
        _ => {
            let options = matches
                .iter()
                .map(|(s, _)| format!("{:?}.{}", s.alias, s.name))
                .collect::<Vec<_>>();
            let hint = if options
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                < options.len()
            {
                "rename one of the overlapping extractor and ingest aliases".to_owned()
            } else {
                format!(
                    "qualify the producer and canonical name: {}. For an imported canonical selector, pin it in siv/runtime.toml [binding_sources]",
                    options.join(", ")
                )
            };
            Err(invalid(
                span,
                format!("ambiguous {kind} source '{selector}': {hint}"),
            )
            .into())
        }
    }
}

// Shape and enum references have already been checked by siv-lang. The raw
// field set belongs exclusively to the producer, even when a target has more fields.
fn check_fields(
    model: &TypeEnv,
    schema: &TypeEnv,
    source: &BoundSource,
    expr: &Expr,
) -> Result<PrimType> {
    // The raw evaluator reads enum spellings as strings. The model's enum
    // compatibility check still owns variant and nominal type resolution.
    let literal = |lit: &Literal| match lit {
        Literal::String(_) | Literal::EnumRef(_) => PrimType::String,
        Literal::Int(_) => PrimType::Int,
        Literal::Bool(_) => PrimType::Bool,
    };
    let visit = |e| check_fields(model, schema, source, e);
    let expect = |node: &Expr, actual: PrimType, expected: PrimType| -> Result<()> {
        if actual != expected {
            return Err(invalid(
                &node.span,
                format!(
                    "filter on '{}' from producer '{}' expects {expected}, found {actual}",
                    source.name, source.alias
                ),
            )
            .into());
        }
        Ok(())
    };
    let ty = match &expr.kind {
        ExprKind::Call { args, .. } => {
            let Some((op, field, _)) = siv_lang::text_filter(expr) else {
                return Err(invalid(&expr.span, "invalid producer text filter".into()).into());
            };
            // Attribute spelling and nominal types are producer-specific.
            // Equal enum spellings must not give an enum String semantics.
            let attr = &args[0].value;
            expect(attr, visit(attr)?, PrimType::String)?;
            if matches!(&attr.kind, ExprKind::FieldAccess{target,..} if model.has_enum_named(&[],target))
                || !matches!(
                    schema.field_info(&source.name, field).map(|f| &f.ty),
                    Some(siv_lang::typecheck::Ty::Prim(PrimType::String))
                )
            {
                return Err(invalid(
                    &attr.span,
                    format!(
                        "{op} expects a String attribute on '{}.{}', found '{field}'",
                        source.alias, source.name
                    ),
                )
                .into());
            }
            PrimType::Bool
        }
        ExprKind::Or(a, b) | ExprKind::And(a, b) => {
            visit(a)?;
            visit(b)?;
            PrimType::Bool
        }
        ExprKind::Arith { left, right, .. } => {
            expect(left, visit(left)?, PrimType::Int)?;
            expect(right, visit(right)?, PrimType::Int)?;
            PrimType::Int
        }
        ExprKind::Not(a) => {
            visit(a)?;
            PrimType::Bool
        }
        ExprKind::Scale { expr: a, .. } => {
            expect(a, visit(a)?, PrimType::Int)?;
            PrimType::Int
        }
        ExprKind::CmpChain { first, rest } => {
            let mut prev = first.as_ref();
            let mut lhs = visit(prev)?;
            for (op, rhs) in rest {
                let ty = visit(rhs)?;
                if matches!(op, CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge) {
                    expect(prev, lhs, PrimType::Int)?;
                }
                expect(rhs, ty, lhs)?;
                // The producer may have optional fields absent from every
                // projected type. Check the raw attribute before filtering.
                if lhs == PrimType::Bool
                    && let Some(attr) = siv_lang::filter_formula_peer(*op, prev, rhs)
                    && let ExprKind::Var(field) | ExprKind::FieldAccess { field, .. } = &attr.kind
                    && schema
                        .field_info(&source.name, field)
                        .is_some_and(|info| info.optional)
                {
                    return Err(invalid(&attr.span, format!(
                        "cannot compare optional Bool field '{field}' from producer '{}' directly with a boolean expression. Compare the field to true or false explicitly",
                        source.alias
                    )).into());
                }
                prev = rhs;
                lhs = ty;
            }
            PrimType::Bool
        }
        ExprKind::Literal(lit) => literal(lit),
        // Shape validation guarantees a homogeneous, non-empty literal list.
        ExprKind::List(items) if !items.is_empty() => literal(&items[0]),
        ExprKind::FieldAccess { target, .. } if model.has_enum_named(&[], target) => {
            PrimType::String
        }
        ExprKind::Var(field)
        | ExprKind::FieldAccess { field, .. }
        | ExprKind::Has { field, .. } => {
            let Some(info) = schema.field_info(&source.name, field) else {
                let fields = schema.entity_fields[&source.name]
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(invalid(&expr.span, format!(
                    "unknown attribute '{field}' on '{}' from producer '{}'. Declared attributes: {fields}",
                    source.name, source.alias
                )).into());
            };
            match &info.ty {
                _ if matches!(expr.kind, ExprKind::Has { .. }) => PrimType::Bool,
                siv_lang::typecheck::Ty::Prim(ty) => *ty,
                siv_lang::typecheck::Ty::Enum(_) => PrimType::String,
                _ => {
                    return Err(invalid(
                        &expr.span,
                        format!("unsupported filter attribute '{field}'"),
                    )
                    .into());
                }
            }
        }
        _ => {
            return Err(
                invalid(&expr.span, "unsupported producer filter expression".into()).into(),
            );
        }
    };
    Ok(ty)
}
