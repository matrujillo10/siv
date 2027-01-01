//! The expression resolver: type checking and name resolution in one pass.
//!
//! `Resolver::expr` checks an expression and, in the same step, records what every name in it
//! means (see [`crate::resolved`]). Lowering consumes that record and never resolves anything
//! itself, so the checker and the lowered formula cannot disagree about what a name denotes.

use super::env::{Ty, TypeEnv};
use super::names::declare_once;
use crate::error::{LangError, Result};
use crate::resolved::{Coefficient, RBinding, RFormula, RTerm, RVar, VarId};
use siv_ir::Span;
use siv_ir::ast::*;
use siv_ir::ir::{CoreCmpOp, CoreLit, TemporalCheck, previous_base, previous_type};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};

/// What a name in scope stands for.
#[derive(Clone, Debug)]
enum Binding {
    /// Rule parameters are symbolic until lowering. A predicate parameter
    /// holds the caller's already resolved argument, with its original IDs.
    Param(Box<Typed>),
    /// A bound entity variable.
    Var {
        id: VarId,
        /// Canonical type of the variable.
        ty: String,
        /// Further canonical types whose fields the variable may also have (an exception's
        /// bound class can map to several metamodel types).
        extra_owners: Vec<String>,
    },
}

pub(super) fn is_temporal_predicate(name: &str) -> bool {
    matches!(name, "modified" | "added" | "deleted")
}

/// Predicate declarations share the variable grammar. Only unqualified
/// primitive names denote scalar parameters.
pub(super) fn predicate_scalar(ty: &QualIdent) -> Option<PrimType> {
    match ty.parts.as_slice() {
        [name] => match name.as_str() {
            "Bool" => Some(PrimType::Bool),
            "Int" => Some(PrimType::Int),
            "String" => Some(PrimType::String),
            _ => None,
        },
        _ => None,
    }
}

/// The names visible at one point of an expression, and the metamodels they resolve in.
#[derive(Clone)]
pub(super) struct Scope<'a> {
    /// The `on` metamodels types, enums and relations are resolved in (empty: all of them).
    pub(super) active: &'a [String],
    names: HashMap<String, Binding>,
    /// Variable whose fields may be written bare (`status` for `rec.status`), used by
    /// exception guards.
    implicit_receiver: Option<String>,
    /// Track both the binding ID (shadowing) and the local parameter name.
    /// Two formal parameters can alias the same argument after inlining.
    present: BTreeSet<(VarId, String, String)>,
    previous_present: BTreeSet<(VarId, String)>,
    pub(super) temporal: bool,
    previous: BTreeSet<VarId>,
    historical: BTreeSet<VarId>,
    current: BTreeSet<VarId>,
    /// The innermost aggregate row may lack a value. Other reads still need guards.
    aggregate_row: Option<VarId>,
}

impl<'a> Scope<'a> {
    pub(super) fn new(active: &'a [String]) -> Self {
        Self {
            active,
            names: HashMap::new(),
            implicit_receiver: None,
            present: BTreeSet::new(),
            previous_present: BTreeSet::new(),
            temporal: false,
            previous: BTreeSet::new(),
            historical: BTreeSet::new(),
            current: BTreeSet::new(),
            aggregate_row: None,
        }
    }

    pub(super) fn bind_param(&mut self, name: &str, ty: PrimType) {
        self.bind_value(
            name,
            Typed::term(Ty::Prim(ty), RTerm::Param(name.to_owned())),
        );
    }

    fn bind_value(&mut self, name: &str, value: Typed) {
        self.names
            .insert(name.to_string(), Binding::Param(Box::new(value)));
    }

    /// Only explicit, positive has() tests grant access. In particular,
    /// neither side of an OR or implication establishes presence here.
    pub(super) fn assume_presence(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::ExistsType(qi) if self.temporal => {
                if let [side, target] = qi.parts.as_slice()
                    && side == "previous"
                    && let Some(Binding::Var { id, .. }) = self.names.get(target)
                {
                    self.previous.insert(*id);
                } else if let [target] = qi.parts.as_slice()
                    && let Some(Binding::Var { id, .. }) = self.names.get(target)
                {
                    self.current.insert(*id);
                }
            }
            ExprKind::HasPrevious { target, field } => {
                if let Some(Binding::Var { id, .. }) = self.names.get(target) {
                    self.previous_present.insert((*id, field.clone()));
                }
            }
            ExprKind::Has { target, field } => {
                if let Some(Binding::Var { id, .. }) = self.names.get(target) {
                    self.present.insert((*id, target.clone(), field.clone()));
                }
            }
            ExprKind::And(a, b) => {
                self.assume_presence(a);
                self.assume_presence(b);
            }
            _ => {}
        }
    }

    fn check_presence(&self, id: VarId, target: &str, field: &str, span: &Span) -> Result<()> {
        if self.aggregate_row != Some(id)
            && !self
                .present
                .contains(&(id, target.to_owned(), field.to_owned()))
        {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!(
                    "optional field '{target}.{field}' needs an explicit has({target}.{field}) in 'when' or to the left of 'and'"
                ),
            });
        }
        Ok(())
    }

    pub(super) fn domain(&self, env: &TypeEnv, ty: &QualIdent) -> Result<String> {
        if self.temporal && ty.parts.len() >= 2 && ty.parts[0] == "previous" {
            let prior = QualIdent::new(ty.parts[1..].to_vec(), ty.span.clone());
            return Ok(previous_type(
                &env.resolve_entity_or_subset(self.active, &prior)?,
            ));
        }
        env.resolve_entity_or_subset(self.active, ty)
    }
    pub(super) fn bind_domain(&mut self, name: &str, id: VarId, domain: &str) {
        if let Some(base) = previous_base(domain) {
            self.historical.insert(id);
            self.previous.insert(id);
            self.bind_var(name, id, base.into());
        } else {
            self.bind_var(name, id, domain.into());
        }
    }
    fn check_current(&self, id: VarId, target: &str, span: &Span) -> Result<()> {
        if self.historical.contains(&id) && !self.current.contains(&id) {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!(
                    "guard a current field of '{target}' with exists({target}) or read previous.{target}"
                ),
            });
        }
        Ok(())
    }

    pub(super) fn bind_var(&mut self, name: &str, id: VarId, ty: String) {
        self.names.insert(
            name.to_string(),
            Binding::Var {
                id,
                ty,
                extra_owners: Vec::new(),
            },
        );
    }

    /// Every canonical type an entity-variable expression may have: its declared type first, then
    /// the further types of an exception's multi-target binding. `None` if `expr` is not a bare
    /// entity variable.
    fn var_types(&self, expr: &Expr) -> Option<Vec<&str>> {
        let ExprKind::Var(name) = &expr.kind else {
            return None;
        };
        match self.names.get(name)? {
            Binding::Var {
                ty, extra_owners, ..
            } => Some(
                std::iter::once(ty.as_str())
                    .chain(extra_owners.iter().map(String::as_str))
                    .collect(),
            ),
            Binding::Param(_) => None,
        }
    }

    fn is_param(&self, name: &str) -> bool {
        matches!(self.names.get(name), Some(Binding::Param(_)))
    }
}

/// A checked expression: its type and its resolved form.
#[derive(Clone, Debug)]
pub(super) struct Typed {
    pub(super) ty: Ty,
    node: Node,
}

#[derive(Clone, Debug)]
enum Node {
    Formula(RFormula),
    Term(RTerm),
    List(Vec<CoreLit>),
}

impl Typed {
    fn formula(f: RFormula) -> Self {
        Self {
            ty: Ty::Prim(PrimType::Bool),
            node: Node::Formula(f),
        }
    }

    fn term(ty: Ty, t: RTerm) -> Self {
        Self {
            ty,
            node: Node::Term(t),
        }
    }

    fn is_formula(&self) -> bool {
        matches!(self.node, Node::Formula(_))
    }

    /// The expression as a formula (a Bool-valued term becomes an atom).
    pub(super) fn into_formula(self) -> RFormula {
        into_formula(self)
    }
}

pub(super) struct Resolver<'e> {
    env: &'e TypeEnv,
    next_var: Cell<u32>,
    /// Predicates currently being expanded (guards against recursion that was reported
    /// separately but must not loop here).
    expanding: RefCell<Vec<String>>,
    /// Every predicate expanded by some resolver sharing this set.
    used_predicates: &'e RefCell<BTreeSet<String>>,
}

impl<'e> Resolver<'e> {
    pub(super) fn new(env: &'e TypeEnv, used_predicates: &'e RefCell<BTreeSet<String>>) -> Self {
        Self {
            env,
            next_var: Cell::new(0),
            expanding: RefCell::new(Vec::new()),
            used_predicates,
        }
    }

    pub(super) fn fresh_var(&self) -> VarId {
        let id = self.next_var.get();
        self.next_var.set(id + 1);
        VarId(id)
    }

    /// Checks that `expr` is a Bool expression and returns it as a formula.
    pub(super) fn formula(&self, scope: &Scope<'_>, expr: &Expr) -> Result<RFormula> {
        let t = self.expr(scope, expr)?;
        if t.ty != Ty::Prim(PrimType::Bool) {
            return Err(LangError::Type {
                span: expr.span.clone(),
                message: format!("expected Bool expression, found {}", t.ty),
            });
        }
        Ok(into_formula(t))
    }

    fn int_term(&self, scope: &Scope<'_>, expr: &Expr) -> Result<(Ty, RTerm)> {
        let t = self.expr(scope, expr)?;
        let ty = t.ty.clone();
        match t.node {
            Node::Term(term) => Ok((ty, term)),
            _ => Err(LangError::Type {
                span: expr.span.clone(),
                message: format!("expected a value expression, found {ty}"),
            }),
        }
    }

    fn scale(&self, scope: &Scope<'_>, coeff: Coefficient, inner: &Expr) -> Result<Typed> {
        let (ty, term) = self.int_term(scope, inner)?;
        if ty != Ty::Prim(PrimType::Int) {
            return Err(LangError::Type {
                span: inner.span.clone(),
                message: format!("linear scaling requires Int operand, found {ty}"),
            });
        }
        Ok(Typed::term(
            ty,
            RTerm::Scale {
                coeff,
                term: Box::new(term),
            },
        ))
    }

    pub(super) fn expr(&self, scope: &Scope<'_>, expr: &Expr) -> Result<Typed> {
        let env = self.env;
        match &expr.kind {
            ExprKind::Or(a, b) => Ok(Typed::formula(RFormula::Or(vec![
                self.formula(scope, a)?,
                self.formula(scope, b)?,
            ]))),
            ExprKind::And(a, b) => {
                let left = self.formula(scope, a)?;
                let mut right = scope.clone();
                right.assume_presence(a);
                Ok(Typed::formula(RFormula::And(vec![
                    left,
                    self.formula(&right, b)?,
                ])))
            }
            ExprKind::Implies(a, b) => Ok(Typed::formula(RFormula::Implies(
                Box::new(self.formula(scope, a)?),
                Box::new(self.formula(scope, b)?),
            ))),
            ExprKind::Not(inner) => Ok(Typed::formula(RFormula::Not(Box::new(
                self.formula(scope, inner)?,
            )))),
            ExprKind::ExistsType(ty) => {
                if scope.temporal {
                    match ty.parts.as_slice() {
                        [side, target]
                            if side == "previous" && scope.names.contains_key(target) =>
                        {
                            return self.temporal_test(
                                scope,
                                target,
                                TemporalCheck::HasPrevious,
                                &expr.span,
                            );
                        }
                        [target]
                            if matches!(scope.names.get(target), Some(Binding::Var { .. })) =>
                        {
                            return self.temporal_test(
                                scope,
                                target,
                                TemporalCheck::HasCurrent,
                                &expr.span,
                            );
                        }
                        _ => {}
                    }
                }
                // No name enters source scope. Lowering alpha-renames the fresh
                // binding if an enclosing variable has the same display name.
                let binding = RBinding {
                    var: RVar {
                        id: self.fresh_var(),
                        name: "witness".into(),
                    },
                    ty: scope.domain(env, ty)?,
                };
                Ok(Typed::formula(RFormula::Quant {
                    kind: QuantKind::Exists,
                    vars: vec![binding],
                    body: Box::new(RFormula::BoolLit(true)),
                }))
            }
            ExprKind::Quant {
                kind,
                vars: qvars,
                body,
            } => {
                let mut inner = scope.clone();
                let mut bound_spans: HashMap<String, Span> = HashMap::new();
                let mut bindings = Vec::with_capacity(qvars.len());
                for v in qvars {
                    if let Some(first) = declare_once(&mut bound_spans, &v.name, &v.span) {
                        return Err(LangError::Type {
                            span: v.span.clone(),
                            message: format!(
                                "duplicate bound variable '{}' in quantifier (first declared at {first})",
                                v.name
                            ),
                        });
                    }
                    let binding = self.bind_quantified(scope, &mut inner, v)?;
                    bindings.push(binding);
                }
                let body = self.formula(&inner, body)?;
                Ok(Typed::formula(RFormula::Quant {
                    kind: *kind,
                    vars: bindings,
                    body: Box::new(body),
                }))
            }
            ExprKind::CmpChain { first, rest } => self.cmp_chain(scope, first, rest),
            ExprKind::Arith { op, left, right } => {
                let (lt, l) = self.int_term(scope, left)?;
                let (rt, r) = self.int_term(scope, right)?;
                if lt != Ty::Prim(PrimType::Int) || rt != Ty::Prim(PrimType::Int) {
                    return Err(LangError::Type {
                        span: expr.span.clone(),
                        message: format!("arithmetic requires Int operands, found {lt} and {rt}"),
                    });
                }
                Ok(Typed::term(
                    Ty::Prim(PrimType::Int),
                    RTerm::Arith {
                        op: *op,
                        left: Box::new(l),
                        right: Box::new(r),
                    },
                ))
            }
            ExprKind::Scale { coeff, expr: inner } => {
                self.scale(scope, Coefficient::Literal(*coeff), inner)
            }
            ExprKind::ParamScale { param, expr: inner } => {
                let coeff = match scope.names.get(param) {
                    Some(Binding::Param(p)) if p.ty == Ty::Prim(PrimType::Int) => match &p.node {
                        Node::Term(RTerm::Param(name)) => Some(Coefficient::Param(name.clone())),
                        Node::Term(RTerm::Lit(CoreLit::Int(n))) => Some(Coefficient::Literal(*n)),
                        _ => None,
                    },
                    _ => None,
                }.ok_or_else(|| LangError::Type {
                    span: expr.span.clone(),
                    message: format!(
                        "linear scaling requires an integer literal or Int rule parameter as coefficient, found '{param}'"
                    ),
                })?;
                self.scale(scope, coeff, inner)
            }
            ExprKind::Acyclic(rel_qi) => {
                let rel = env.find_binary_relation_in_scope(scope.active, rel_qi)?;
                let recv_root = env.root_entity.get(&rel.receiver);
                let param_root = env.root_entity.get(&rel.params[0]);
                if recv_root != param_root {
                    return Err(LangError::Type {
                        span: rel_qi.span.clone(),
                        message: format!(
                            "acyclic({}) requires a homogeneous relation over the same entity type, found ({} -> {})",
                            rel.canonical, rel.receiver, rel.params[0]
                        ),
                    });
                }
                Ok(Typed::formula(RFormula::Acyclic {
                    relation: rel.canonical,
                    receiver: rel.receiver,
                }))
            }
            ExprKind::HasPrevious { target, field } => {
                if !scope.temporal {
                    return Err(LangError::Type {
                        span: expr.span.clone(),
                        message: "has(previous...) requires a temporal rule".into(),
                    });
                }
                let (id, info) = self.previous_field(scope, target, field, &expr.span)?;
                if !info.optional {
                    return Err(LangError::Type {
                        span: expr.span.clone(),
                        message: format!(
                            "has(previous.{target}.{field}) is only valid on optional fields"
                        ),
                    });
                }
                Ok(Typed::formula(RFormula::HasPrevious {
                    var: id,
                    field: field.clone(),
                }))
            }
            ExprKind::Has { target, field } => {
                let binding = scope
                    .names
                    .get(target)
                    .ok_or_else(|| unknown_variable(&expr.span, target, scope))?;
                match binding {
                    Binding::Var {
                        id,
                        ty,
                        extra_owners,
                    } => {
                        scope.check_current(*id, target, &expr.span)?;
                        if !env.entity_fields.contains_key(ty) {
                            return Err(LangError::Type {
                                span: expr.span.clone(),
                                message: format!("entity '{ty}' has no field definitions"),
                            });
                        }
                        let Some(finfo) = field_of(env, ty, extra_owners, field) else {
                            return Err(LangError::Type {
                                span: expr.span.clone(),
                                message: format!("type '{ty}' has no field '{field}'"),
                            });
                        };
                        if !finfo.optional {
                            return Err(LangError::Type {
                                span: expr.span.clone(),
                                message: format!(
                                    "has({target}.{field}) is only valid on optional fields (declared with '{field}?: ...'); '{ty}.{field}' is required"
                                ),
                            });
                        }
                        Ok(Typed::formula(RFormula::Has {
                            var: *id,
                            field: field.clone(),
                        }))
                    }
                    Binding::Param(p) => Err(LangError::Type {
                        span: expr.span.clone(),
                        message: format!("has() requires an entity variable, found {}", p.ty),
                    }),
                }
            }
            ExprKind::Count { var, filter } => {
                let mut inner = scope.clone();
                let binding = self.bind_quantified(scope, &mut inner, var)?;
                inner.aggregate_row = None;
                let filter = match filter {
                    Some(f) => Some(Box::new(self.formula(&inner, f)?)),
                    None => None,
                };
                Ok(Typed::term(
                    Ty::Prim(PrimType::Int),
                    RTerm::Count {
                        var: binding,
                        filter,
                    },
                ))
            }
            ExprKind::Aggregate {
                kind,
                value,
                var,
                filter,
            } => {
                let mut inner = scope.clone();
                let binding = self.bind_quantified(scope, &mut inner, var)?;
                inner.aggregate_row = None;
                let filter = match filter {
                    Some(f) => Some(Box::new(self.formula(&inner, f)?)),
                    None => None,
                };
                // Skip a missing contribution only for the aggregate's row.
                // An unguarded outer operand could silently omit every row.
                inner.aggregate_row = Some(binding.var.id);
                let (vt, value_term) = self.int_term(&inner, value)?;
                if vt != Ty::Prim(PrimType::Int) {
                    return Err(LangError::Type {
                        span: value.span.clone(),
                        message: format!("aggregate expression must evaluate to Int, found {vt}"),
                    });
                }
                Ok(Typed::term(
                    Ty::Prim(PrimType::Int),
                    RTerm::Aggregate {
                        kind: *kind,
                        value: Box::new(value_term),
                        var: binding,
                        filter,
                    },
                ))
            }
            ExprKind::FieldAccess { target, field } => {
                if let Some(binding) = scope.names.get(target) {
                    match binding {
                        Binding::Var {
                            id,
                            ty,
                            extra_owners,
                        } => {
                            scope.check_current(*id, target, &expr.span)?;
                            if !env.entity_fields.contains_key(ty) {
                                return Err(LangError::Type {
                                    span: expr.span.clone(),
                                    message: format!("entity '{ty}' has no field definitions"),
                                });
                            }
                            let finfo =
                                field_of(env, ty, extra_owners, field).ok_or_else(|| {
                                    LangError::Type {
                                        span: expr.span.clone(),
                                        message: format!("type '{ty}' has no field '{field}'"),
                                    }
                                })?;
                            if finfo.optional {
                                scope.check_presence(*id, target, field, &expr.span)?;
                            }

                            Ok(Typed {
                                ty: finfo.ty.clone(),
                                node: Node::Term(RTerm::Attr {
                                    var: *id,
                                    field: field.clone(),
                                }),
                            })
                        }
                        Binding::Param(p) => Err(LangError::Type {
                            span: expr.span.clone(),
                            message: format!(
                                "cannot access field '{field}' on non-entity type {}",
                                p.ty
                            ),
                        }),
                    }
                } else if env.has_enum_named(scope.active, target) {
                    // `Enum.Variant`
                    let qi = QualIdent::new(vec![target.clone(), field.clone()], expr.span.clone());
                    let lit = env.resolve_enum_literal(scope.active, &qi)?;
                    let CoreLit::Enum { enum_canonical, .. } = &lit else {
                        unreachable!("resolve_enum_literal returns an enum literal");
                    };
                    Ok(Typed::term(
                        Ty::Enum(enum_canonical.clone()),
                        RTerm::Lit(lit),
                    ))
                } else {
                    // Neither a variable in scope nor an enum: the user most likely mistyped or
                    // forgot to declare a variable, so do not talk about enums.
                    Err(unknown_variable(&expr.span, target, scope))
                }
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.method_call(scope, receiver, method, args, &expr.span),
            ExprKind::Call { callee, args }
                if scope.temporal && is_temporal_predicate(&callee.as_dotted()) =>
            {
                if let [arg] = args.as_slice()
                    && arg.name.is_none()
                    && let ExprKind::Var(target) = &arg.value.kind
                {
                    let test = match callee.last() {
                        "added" => TemporalCheck::HasPrevious,
                        "deleted" => TemporalCheck::HasCurrent,
                        _ => TemporalCheck::Modified,
                    };
                    let t = self.temporal_test(scope, target, test, &expr.span)?;
                    return Ok(if test == TemporalCheck::Modified {
                        t
                    } else {
                        Typed::formula(RFormula::Not(Box::new(t.into_formula())))
                    });
                }
                Err(LangError::Type {
                    span: expr.span.clone(),
                    message: format!("{}() requires one bound entity", callee.last()),
                })
            }
            ExprKind::Call { callee, args } => self.predicate_call(scope, callee, args, &expr.span),
            ExprKind::Var(name) => match scope.names.get(name) {
                Some(Binding::Var { id, ty, .. }) => {
                    if scope.historical.contains(id) {
                        return Err(LangError::Type {
                            span: expr.span.clone(),
                            message: "use explicit fields of a previous-domain variable".into(),
                        });
                    }
                    Ok(Typed::term(Ty::Entity(ty.clone()), RTerm::Var(*id)))
                }
                Some(Binding::Param(p)) => Ok(*p.clone()),
                None => self.implicit_field(scope, name, &expr.span),
            },
            ExprKind::List(lits) => {
                if lits.is_empty() {
                    return Err(LangError::Type {
                        span: expr.span.clone(),
                        message: "empty list literal is not allowed".to_string(),
                    });
                }
                let (first_ty, first_lit) = resolve_literal(env, scope.active, &lits[0])?;
                let mut core = vec![first_lit];
                for lit in &lits[1..] {
                    let (t, l) = resolve_literal(env, scope.active, lit)?;
                    if t != first_ty {
                        return Err(LangError::Type {
                            span: expr.span.clone(),
                            message: format!(
                                "heterogeneous list literal: expected {first_ty}, found {t}"
                            ),
                        });
                    }
                    core.push(l);
                }
                Ok(Typed {
                    ty: Ty::List(Box::new(first_ty)),
                    node: Node::List(core),
                })
            }
            ExprKind::Literal(lit) => {
                // Three-component names also denote qualified enum variants.
                // Reserve previous.<variable> only in a temporal rule.
                if scope.temporal
                    && let Literal::EnumRef(qi) = lit
                    && let [side, target, field] = qi.parts.as_slice()
                    && side == "previous"
                    && scope.names.contains_key(target)
                {
                    return self.previous_attr(scope, target, field, &expr.span);
                }
                let (ty, core) = resolve_literal(env, scope.active, lit)?;
                Ok(Typed::term(ty, RTerm::Lit(core)))
            }
        }
    }

    fn temporal_test(
        &self,
        scope: &Scope<'_>,
        target: &str,
        check: TemporalCheck,
        span: &Span,
    ) -> Result<Typed> {
        let Some(Binding::Var { id, .. }) = scope.names.get(target) else {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!("expected a bound temporal entity, found '{target}'"),
            });
        };
        let old = scope.historical.contains(id);
        if (old && check == TemporalCheck::HasPrevious)
            || (!old && check == TemporalCheck::HasCurrent)
        {
            return Ok(Typed::formula(RFormula::BoolLit(true)));
        }
        Ok(Typed::formula(RFormula::Temporal { var: *id, check }))
    }

    fn previous_field(
        &self,
        scope: &Scope<'_>,
        target: &str,
        field: &str,
        span: &Span,
    ) -> Result<(VarId, &super::FieldInfo)> {
        let Some(Binding::Var { id, ty, .. }) = scope.names.get(target) else {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!("previous.{target} requires an entity variable"),
            });
        };
        if !scope.previous.contains(id) {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!(
                    "guard previous.{target}.{field} with exists(previous.{target}) in 'when' or to the left of 'and'"
                ),
            });
        }
        let info = self
            .env
            .field_info(ty, field)
            .ok_or_else(|| LangError::Type {
                span: span.clone(),
                message: format!("type '{ty}' has no field '{field}'"),
            })?;
        Ok((*id, info))
    }

    fn previous_attr(
        &self,
        scope: &Scope<'_>,
        target: &str,
        field: &str,
        span: &Span,
    ) -> Result<Typed> {
        let (id, info) = self.previous_field(scope, target, field, span)?;
        if info.optional
            && scope.aggregate_row != Some(id)
            && !scope.previous_present.contains(&(id, field.to_owned()))
        {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!(
                    "optional previous.{target}.{field} requires an explicit has(previous.{target}.{field}) in 'when' or to the left of 'and'"
                ),
            });
        }
        Ok(Typed::term(
            info.ty.clone(),
            RTerm::PreviousAttr {
                var: id,
                field: field.into(),
            },
        ))
    }

    /// Binds the variable of a `forall`/`exists`/`count`/aggregate into `inner`.
    fn bind_quantified(
        &self,
        outer: &Scope<'_>,
        inner: &mut Scope<'_>,
        v: &VarDecl,
    ) -> Result<RBinding> {
        if outer.is_param(&v.name) {
            return Err(LangError::Type {
                span: v.span.clone(),
                message: format!(
                    "quantified variable '{}' cannot shadow rule parameter '{}'",
                    v.name, v.name
                ),
            });
        }
        let canon = outer.domain(self.env, &v.ty)?;
        let id = self.fresh_var();
        inner.bind_domain(&v.name, id, &canon);
        Ok(RBinding {
            var: RVar {
                id,
                name: v.name.clone(),
            },
            ty: canon,
        })
    }

    /// A bare name that is a field of the scope's implicit receiver (exception guards).
    fn implicit_field(&self, scope: &Scope<'_>, name: &str, span: &Span) -> Result<Typed> {
        let unknown = || unknown_variable(span, name, scope);
        let recv = scope.implicit_receiver.as_ref().ok_or_else(unknown)?;
        let Some(Binding::Var {
            id,
            ty,
            extra_owners,
        }) = scope.names.get(recv)
        else {
            return Err(unknown());
        };
        let finfo = field_of(self.env, ty, extra_owners, name).ok_or_else(unknown)?;
        if finfo.optional {
            scope.check_presence(*id, recv, name, span)?;
        }

        Ok(Typed {
            ty: finfo.ty.clone(),
            node: Node::Term(RTerm::Attr {
                var: *id,
                field: name.to_string(),
            }),
        })
    }

    fn cmp_chain(&self, scope: &Scope<'_>, first: &Expr, rest: &[(CmpOp, Expr)]) -> Result<Typed> {
        let env = self.env;
        let mut prev = self.expr(scope, first)?;
        let mut prev_span = first.span.clone();
        let mut parts = Vec::with_capacity(rest.len());
        for (op, rhs) in rest {
            let rhs_t = self.expr(scope, rhs)?;
            let span = prev_span.merge(&rhs.span);
            let part = match op {
                CmpOp::Eq | CmpOp::Ne => {
                    if !types_comparable_eq(env, &prev.ty, &rhs_t.ty) {
                        return Err(LangError::Type {
                            span,
                            message: format!(
                                "cannot compare {} and {} with '{op}'",
                                prev.ty, rhs_t.ty
                            ),
                        });
                    }
                    let core_op = if *op == CmpOp::Eq {
                        CoreCmpOp::Eq
                    } else {
                        CoreCmpOp::Ne
                    };
                    if prev.is_formula() || rhs_t.is_formula() {
                        RFormula::BoolCmp {
                            op: core_op,
                            left: Box::new(into_formula(prev.clone())),
                            right: Box::new(into_formula(rhs_t.clone())),
                        }
                    } else {
                        RFormula::Cmp {
                            op: core_op,
                            left: into_term(&prev, &prev_span)?,
                            right: into_term(&rhs_t, &rhs.span)?,
                        }
                    }
                }
                CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge => {
                    if prev.ty != Ty::Prim(PrimType::Int) || rhs_t.ty != Ty::Prim(PrimType::Int) {
                        return Err(LangError::Type {
                            span,
                            message: format!(
                                "ordering operator '{op}' requires Int operands, found {} and {}",
                                prev.ty, rhs_t.ty
                            ),
                        });
                    }
                    let core_op = match op {
                        CmpOp::Lt => CoreCmpOp::Lt,
                        CmpOp::Le => CoreCmpOp::Le,
                        CmpOp::Gt => CoreCmpOp::Gt,
                        _ => CoreCmpOp::Ge,
                    };
                    RFormula::Cmp {
                        op: core_op,
                        left: into_term(&prev, &prev_span)?,
                        right: into_term(&rhs_t, &rhs.span)?,
                    }
                }
                CmpOp::In => match (&rhs_t.ty, &rhs_t.node) {
                    (Ty::List(elem_ty), Node::List(lits)) => {
                        if !types_comparable_eq(env, &prev.ty, elem_ty) {
                            return Err(LangError::Type {
                                span,
                                message: format!(
                                    "cannot test membership of {} in {}",
                                    prev.ty, rhs_t.ty
                                ),
                            });
                        }
                        // Inlining a Bool argument can leave a formula here.
                        // Match each literal exactly as for Boolean equality.
                        let mut choices = Vec::with_capacity(lits.len());
                        for lit in lits {
                            choices.push(match (&prev.node, lit) {
                                (Node::Formula(left), CoreLit::Bool(value)) => RFormula::BoolCmp {
                                    op: CoreCmpOp::Eq,
                                    left: Box::new(left.clone()),
                                    right: Box::new(RFormula::BoolLit(*value)),
                                },
                                _ => RFormula::Cmp {
                                    op: CoreCmpOp::Eq,
                                    left: into_term(&prev, &prev_span)?,
                                    right: RTerm::Lit(lit.clone()),
                                },
                            });
                        }
                        RFormula::Or(choices)
                    }
                    _ => {
                        return Err(LangError::Type {
                            span: rhs.span.clone(),
                            message: format!(
                                "right-hand side of 'in' must be a list, found {}",
                                rhs_t.ty
                            ),
                        });
                    }
                },
            };
            parts.push(part);
            prev = rhs_t;
            prev_span = rhs.span.clone();
        }
        let node = if parts.len() == 1 {
            parts.remove(0)
        } else {
            RFormula::And(parts)
        };
        Ok(Typed::formula(node))
    }

    fn method_call(
        &self,
        scope: &Scope<'_>,
        receiver: &str,
        method: &str,
        args: &[Arg],
        span: &Span,
    ) -> Result<Typed> {
        let env = self.env;
        let (recv_id, recv_canon, recv_extra) = match scope.names.get(receiver) {
            None => return Err(unknown_variable(span, receiver, scope)),
            Some(Binding::Var {
                id,
                ty,
                extra_owners,
            }) => (*id, ty.clone(), extra_owners.clone()),
            Some(Binding::Param(p)) => {
                return Err(LangError::Type {
                    span: span.clone(),
                    message: format!(
                        "cannot invoke relation '{method}' on non-entity type {}",
                        p.ty
                    ),
                });
            }
        };

        if scope.historical.contains(&recv_id) {
            return Err(LangError::Type {
                span: span.clone(),
                message: "previous-domain relations are not supported".into(),
            });
        }
        if method == "reaches" {
            return self.reaches_call(scope, recv_id, &recv_canon, &recv_extra, args, span);
        }

        let rel = if recv_extra.is_empty() {
            env.find_relation_for_receiver(scope.active, &recv_canon, method, span)?
        } else {
            // An exception's multi-target variable: the relation may be declared on any of its
            // types, whatever order the binding lists them in; two different ones are ambiguous.
            let mut found: Vec<super::RelationInfo> = Vec::new();
            let mut first_err = None;
            for owner in std::iter::once(&recv_canon).chain(recv_extra.iter()) {
                match env.find_relation_for_receiver(scope.active, owner, method, span) {
                    Ok(r) => {
                        if !found.iter().any(|f| f.canonical == r.canonical) {
                            found.push(r);
                        }
                    }
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
            }
            match found.len() {
                1 => found.remove(0),
                0 => return Err(first_err.expect("at least one receiver type was tried")),
                _ => {
                    return Err(LangError::Type {
                        span: span.clone(),
                        message: format!(
                            "relation '{method}' is ambiguous for '{receiver}': it is declared as {}",
                            found
                                .iter()
                                .map(|r| format!("'{}'", r.canonical))
                                .collect::<Vec<_>>()
                                .join(" and ")
                        ),
                    });
                }
            }
        };
        if args.len() != rel.params.len() {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!(
                    "relation '{}' expects {} argument(s), found {}",
                    rel.canonical,
                    rel.params.len(),
                    args.len()
                ),
            });
        }
        let mut arg_ids = Vec::with_capacity(args.len());
        for (arg, expected_canon) in args.iter().zip(rel.params.iter()) {
            if arg.name.is_some() {
                return Err(LangError::Type {
                    span: arg.span.clone(),
                    message: format!(
                        "relation '{}' does not accept named arguments",
                        rel.canonical
                    ),
                });
            }
            let aty = self.expr(scope, &arg.value)?;
            let fits = |ac: &str| {
                scope
                    .var_types(&arg.value)
                    .unwrap_or_else(|| vec![ac])
                    .iter()
                    .any(|t| env.is_subtype(t, expected_canon))
            };
            match (&aty.ty, &aty.node) {
                (Ty::Entity(ac), Node::Term(RTerm::Var(id))) if fits(ac) => {
                    arg_ids.push(*id);
                }
                _ => {
                    return Err(LangError::Type {
                        span: arg.span.clone(),
                        message: format!(
                            "relation '{}' expects argument of type '{expected_canon}', found {}",
                            rel.canonical, aty.ty
                        ),
                    });
                }
            }
        }
        Ok(Typed::formula(RFormula::Rel {
            relation: rel.canonical,
            receiver: recv_id,
            args: arg_ids,
        }))
    }

    /// Expands `callee(args)` in the *caller's* scope: the predicate body is resolved against the
    /// caller's active metamodels, with its parameters bound to the argument variables.
    fn predicate_call(
        &self,
        scope: &Scope<'_>,
        callee: &QualIdent,
        args: &[Arg],
        span: &Span,
    ) -> Result<Typed> {
        let env = self.env;
        let pname = callee.as_dotted();
        if let Some(op) = CoreCmpOp::text_predicate(&pname) {
            let [text, pattern] = args else {
                return Err(LangError::Type {
                    span: span.clone(),
                    message: format!("{pname} expects two positional String arguments"),
                });
            };
            if text.name.is_some() || pattern.name.is_some() {
                return Err(LangError::Type {
                    span: span.clone(),
                    message: format!("{pname} expects two positional String arguments"),
                });
            }
            let string = |arg: &Arg| {
                let value = self.expr(scope, &arg.value)?;
                if value.ty != Ty::Prim(PrimType::String) {
                    return Err(LangError::Type {
                        span: arg.span.clone(),
                        message: format!("{pname} expects String, found {}", value.ty),
                    });
                }
                into_term(&value, &arg.span)
            };
            let left = string(text)?;
            let right = string(pattern)?;
            // Preserve the finite string domain. Predicate expansion has
            // already resolved the supplied argument in the caller's scope.
            if !matches!(right, RTerm::Lit(CoreLit::String(_)) | RTerm::Param(_)) {
                return Err(LangError::Type {
                    span: pattern.span.clone(),
                    message: format!(
                        "{pname} pattern must be a String literal or a fixed rule parameter"
                    ),
                });
            }
            return Ok(Typed::formula(RFormula::Cmp { op, left, right }));
        }
        let pred = env.predicates.get(&pname).ok_or_else(|| LangError::Type {
            span: callee.span.clone(),
            message: format!("unknown predicate '{pname}'"),
        })?;
        if args.len() != pred.params.len() {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!(
                    "predicate '{pname}' expects {} argument(s), found {}",
                    pred.params.len(),
                    args.len()
                ),
            });
        }
        // Check arguments in the caller, then require the predicate to guard
        // its own field reads even when all known callers check presence.
        let mut inner = Scope::new(scope.active);
        for (arg, param) in args.iter().zip(pred.params.iter()) {
            if arg.name.is_some() {
                return Err(LangError::Type {
                    span: arg.span.clone(),
                    message: format!("predicate '{pname}' does not accept named arguments"),
                });
            }
            if let Some(ty) = predicate_scalar(&param.ty) {
                let actual = self.expr(scope, &arg.value)?;
                if actual.ty != Ty::Prim(ty) {
                    return Err(LangError::Type {
                        span: arg.span.clone(),
                        message: format!(
                            "predicate '{pname}' parameter '{}' expects '{ty}', found {}",
                            param.name, actual.ty
                        ),
                    });
                }
                inner.bind_value(&param.name, actual);
                continue;
            }
            let expected = env
                .resolve_entity_or_subset(scope.active, &param.ty)
                .map_err(|e| in_predicate(e, &pname, span))?;
            let actual = self.expr(scope, &arg.value)?;
            // An exception's multi-target variable fits if any of its types does.
            let fits = |ac: &str| {
                scope
                    .var_types(&arg.value)
                    .unwrap_or_else(|| vec![ac])
                    .iter()
                    .any(|t| env.is_subtype(t, &expected))
            };
            match (&actual.ty, &actual.node) {
                (Ty::Entity(ac), Node::Term(RTerm::Var(id))) if fits(ac) => {
                    // Inside the body the parameter is the argument variable, typed as declared.
                    inner.bind_var(&param.name, *id, expected);
                }
                _ => {
                    return Err(LangError::Type {
                        span: arg.span.clone(),
                        message: format!(
                            "predicate '{pname}' parameter '{}' expects '{expected}', found {}",
                            param.name, actual.ty
                        ),
                    });
                }
            }
        }
        if self.expanding.borrow().iter().any(|p| p == &pname) {
            // A recursive call is reported once per predicate on the cycle by
            // `check_predicate_cycles`; stop expanding here so the checker terminates.
            return Ok(Typed::formula(RFormula::BoolLit(false)));
        }
        self.used_predicates.borrow_mut().insert(pname.clone());
        self.expanding.borrow_mut().push(pname.clone());
        let body = self.expr(&inner, &pred.body);
        self.expanding.borrow_mut().pop();
        let body = body.map_err(|e| in_predicate(e, &pname, span))?;
        if body.ty != Ty::Prim(PrimType::Bool) {
            return Err(LangError::Type {
                span: pred.body.span.clone(),
                message: format!(
                    "predicate '{pname}' must return Bool, found {} (called at {span})",
                    body.ty
                ),
            });
        }
        Ok(Typed::formula(into_formula(body)))
    }

    fn reaches_call(
        &self,
        scope: &Scope<'_>,
        recv_id: VarId,
        recv_canon: &str,
        recv_extra: &[String],
        args: &[Arg],
        span: &Span,
    ) -> Result<Typed> {
        let env = self.env;
        if args.len() < 2 {
            return Err(LangError::Type {
                span: span.clone(),
                message: "reaches() requires target argument and 'via:' relation (e.g. a.reaches(b, via: calls))".to_string(),
            });
        }
        if args[0].name.is_some() {
            return Err(LangError::Type {
                span: args[0].span.clone(),
                message: "first argument to reaches() must be positional target entity".to_string(),
            });
        }
        let target = self.expr(scope, &args[0].value)?;
        let (target_canon, target_id) = match (&target.ty, &target.node) {
            (Ty::Entity(c), Node::Term(RTerm::Var(id))) => (c.clone(), *id),
            _ => {
                return Err(LangError::Type {
                    span: args[0].span.clone(),
                    message: format!(
                        "reaches() target must be an entity/subset, found {}",
                        target.ty
                    ),
                });
            }
        };

        let mut via_rel = None;
        let mut avoiding_canon: Option<(String, Span)> = None;
        for arg in &args[1..] {
            match arg.name.as_deref() {
                Some("via") => {
                    if via_rel.is_some() {
                        return Err(LangError::Type {
                            span: arg.span.clone(),
                            message: "duplicate 'via:' argument in reaches()".to_string(),
                        });
                    }
                    let rel_qi = expr_to_qual_ident(&arg.value).ok_or_else(|| LangError::Type {
                        span: arg.span.clone(),
                        message: "'via:' argument must be a relation name".to_string(),
                    })?;
                    let rel = env.find_binary_relation_in_scope(scope.active, &rel_qi)?;
                    via_rel = Some((rel, arg.span.clone()));
                }
                Some("avoiding") => {
                    if avoiding_canon.is_some() {
                        return Err(LangError::Type {
                            span: arg.span.clone(),
                            message: "duplicate 'avoiding:' argument in reaches()".to_string(),
                        });
                    }
                    let avoid_qi =
                        expr_to_qual_ident(&arg.value).ok_or_else(|| LangError::Type {
                            span: arg.span.clone(),
                            message: "'avoiding:' argument must be an entity or subset name"
                                .to_string(),
                        })?;
                    let canon = env.resolve_entity_or_subset(scope.active, &avoid_qi)?;
                    avoiding_canon = Some((canon, arg.span.clone()));
                }
                Some(other) => {
                    return Err(LangError::Type {
                        span: arg.span.clone(),
                        message: format!("unknown named argument '{other}' in reaches()"),
                    });
                }
                None => {
                    return Err(LangError::Type {
                        span: arg.span.clone(),
                        message:
                            "extra arguments to reaches() must be named ('via:' or 'avoiding:')"
                                .to_string(),
                    });
                }
            }
        }

        let Some((rel, via_span)) = via_rel else {
            return Err(LangError::Type {
                span: span.clone(),
                message: "reaches() is missing required 'via:' relation argument".to_string(),
            });
        };

        // Graph reachability requires a homogeneous relation over one root entity,
        // and receiver, target, and avoiding must belong to that same root entity.
        let rel_recv_root = env.root_entity.get(&rel.receiver);
        let rel_param_root = env.root_entity.get(&rel.params[0]);
        if rel_recv_root != rel_param_root {
            return Err(LangError::Type {
                span: via_span,
                message: format!(
                    "reaches() 'via:' relation '{}' must be homogeneous over the same entity type, found ({} -> {})",
                    rel.canonical, rel.receiver, rel.params[0]
                ),
            });
        }
        let graph_root = rel_recv_root;
        let recv_fits = std::iter::once(recv_canon)
            .chain(recv_extra.iter().map(String::as_str))
            .any(|c| env.root_entity.get(c) == graph_root);
        if !recv_fits {
            return Err(LangError::Type {
                span: span.clone(),
                message: format!(
                    "reaches() receiver '{recv_canon}' is incompatible with relation '{}' over '{}'",
                    rel.canonical, rel.receiver
                ),
            });
        }
        let target_fits = scope
            .var_types(&args[0].value)
            .unwrap_or_else(|| vec![target_canon.as_str()])
            .iter()
            .any(|c| env.root_entity.get(*c) == graph_root);
        if !target_fits {
            return Err(LangError::Type {
                span: args[0].span.clone(),
                message: format!(
                    "reaches() target '{target_canon}' is incompatible with relation '{}' over '{}'",
                    rel.canonical, rel.params[0]
                ),
            });
        }
        let avoiding = match avoiding_canon {
            Some((avoid_ty, avoid_span)) => {
                if env.root_entity.get(&avoid_ty) != graph_root {
                    return Err(LangError::Type {
                        span: avoid_span,
                        message: format!(
                            "reaches() 'avoiding:' type '{avoid_ty}' is incompatible with relation '{}' over '{}'",
                            rel.canonical, rel.receiver
                        ),
                    });
                }
                Some(avoid_ty)
            }
            None => None,
        };

        Ok(Typed::formula(RFormula::Reaches {
            from: recv_id,
            to: target_id,
            via: rel.canonical,
            avoiding,
        }))
    }
}

/// Field `field` of a variable of canonical type `ty` (or, failing that, of one of the further
/// owner types an exception's bound class can have).
fn field_of<'a>(
    env: &'a TypeEnv,
    ty: &str,
    extra_owners: &[String],
    field: &str,
) -> Option<&'a super::env::FieldInfo> {
    env.field_info(ty, field)
        .or_else(|| extra_owners.iter().find_map(|o| env.field_info(o, field)))
}

fn into_formula(t: Typed) -> RFormula {
    match t.node {
        Node::Formula(f) => f,
        Node::Term(RTerm::Lit(CoreLit::Bool(b))) => RFormula::BoolLit(b),
        Node::Term(term) => RFormula::Atom(term),
        // A list never has type Bool, so it cannot reach a formula position.
        Node::List(_) => RFormula::BoolLit(false),
    }
}

fn into_term(t: &Typed, span: &Span) -> Result<RTerm> {
    match &t.node {
        Node::Term(term) => Ok(term.clone()),
        _ => Err(LangError::Type {
            span: span.clone(),
            message: format!("expected a value expression, found {}", t.ty),
        }),
    }
}

/// Appends the call site to an error raised while expanding a predicate body.
fn in_predicate(e: LangError, pname: &str, call_site: &Span) -> LangError {
    match e {
        LangError::Type { span, message } => LangError::Type {
            span,
            message: format!("{message} (in predicate '{pname}' called at {call_site})"),
        },
        other => other,
    }
}

/// "unknown variable 'x'", with a did-you-mean when an in-scope variable is a close spelling.
fn unknown_variable(span: &Span, name: &str, scope: &Scope<'_>) -> LangError {
    let mut in_scope: Vec<&str> = scope.names.keys().map(String::as_str).collect();
    in_scope.sort_unstable();
    let suggestion = in_scope
        .iter()
        .map(|cand| (edit_distance(name, cand), *cand))
        .filter(|(d, cand)| *d <= 2 && d * 2 <= name.len().max(cand.len()))
        .min_by_key(|(d, _)| *d)
        .map(|(_, cand)| format!("; did you mean '{cand}'?"))
        .unwrap_or_default();
    LangError::Type {
        span: span.clone(),
        message: format!("unknown variable '{name}'{suggestion}"),
    }
}

/// Levenshtein distance (case-sensitive), enough for short identifiers.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

fn expr_to_qual_ident(expr: &Expr) -> Option<QualIdent> {
    match &expr.kind {
        ExprKind::Var(s) => Some(QualIdent::new(vec![s.clone()], expr.span.clone())),
        ExprKind::FieldAccess { target, field } => Some(QualIdent::new(
            vec![target.clone(), field.clone()],
            expr.span.clone(),
        )),
        ExprKind::Literal(Literal::EnumRef(qi)) => Some(qi.clone()),
        _ => None,
    }
}

/// Type and canonical value of a literal, resolving enum references in `active`.
fn resolve_literal(env: &TypeEnv, active: &[String], lit: &Literal) -> Result<(Ty, CoreLit)> {
    let core = env.core_literal(active, lit)?;
    let ty = match &core {
        CoreLit::String(_) => Ty::Prim(PrimType::String),
        CoreLit::Int(_) => Ty::Prim(PrimType::Int),
        CoreLit::Bool(_) => Ty::Prim(PrimType::Bool),
        CoreLit::Enum { enum_canonical, .. } => Ty::Enum(enum_canonical.clone()),
    };
    Ok((ty, core))
}

pub(super) fn check_literal(
    env: &TypeEnv,
    active_mms: &[String],
    lit: &Literal,
    _span: &Span,
) -> Result<Ty> {
    resolve_literal(env, active_mms, lit).map(|(ty, _)| ty)
}

/// A resolved exception guard: the guarded variable and the formula over it.
pub(crate) struct ResolvedGuard {
    pub(crate) var: RVar,
    pub(crate) formula: RFormula,
}

/// Resolves the `when` guard of an `except` item in the scope of the excepted object.
///
/// `target_var` is the rule's `for` variable the exception binds to and `target_canons` the
/// canonical types of the binding's targets. Bare names (`status`) are fields of that variable;
/// enum literals, types and relations resolve against the metamodels of the targets; rule
/// parameters are not in scope. This is the only place exception guards are resolved: the
/// typechecker uses it to validate them and lowering to produce the formula the merger attaches.
pub(crate) fn resolve_exception_guard(
    env: &TypeEnv,
    target_var: &str,
    target_canons: &[String],
    when: &Expr,
) -> Result<ResolvedGuard> {
    let Some((first, rest)) = target_canons.split_first() else {
        return Err(LangError::Type {
            span: when.span.clone(),
            message: "exception guard has no bound target type".to_string(),
        });
    };
    let mut active: Vec<String> = Vec::new();
    for t in target_canons {
        if let Some(mm) = env.metamodel_of(t)
            && !active.iter().any(|m| m == mm)
        {
            active.push(mm.to_string());
        }
    }
    let used = RefCell::new(BTreeSet::new());
    let resolver = Resolver::new(env, &used);
    let id = resolver.fresh_var();
    let mut scope = Scope::new(&active);
    scope.names.insert(
        target_var.to_string(),
        Binding::Var {
            id,
            ty: first.clone(),
            extra_owners: rest.to_vec(),
        },
    );
    scope.implicit_receiver = Some(target_var.to_string());
    let typed = resolver.expr(&scope, when)?;
    if typed.ty != Ty::Prim(PrimType::Bool) {
        return Err(LangError::Type {
            span: when.span.clone(),
            message: format!("exception 'when' guard must be Bool, found {}", typed.ty),
        });
    }
    Ok(ResolvedGuard {
        var: RVar {
            id,
            name: target_var.to_string(),
        },
        formula: into_formula(typed),
    })
}

pub(super) fn check_literal_matches_prim(
    lit: &Literal,
    expected: PrimType,
    span: &Span,
) -> Result<()> {
    let ok = matches!(
        (lit, expected),
        (Literal::String(_), PrimType::String)
            | (Literal::Int(_), PrimType::Int)
            | (Literal::Bool(_), PrimType::Bool)
    );
    if ok {
        Ok(())
    } else {
        let found = match lit {
            Literal::String(_) => "String",
            Literal::Int(_) => "Int",
            Literal::Bool(_) => "Bool",
            Literal::EnumRef(_) => "enum value",
        };
        Err(LangError::Type {
            span: span.clone(),
            message: format!("expected literal of type {expected}, found {found}"),
        })
    }
}

fn types_comparable_eq(env: &TypeEnv, a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Prim(p1), Ty::Prim(p2)) => p1 == p2,
        (Ty::Enum(e1), Ty::Enum(e2)) => e1 == e2,
        (Ty::Entity(c1), Ty::Entity(c2)) => env.root_entity.get(c1) == env.root_entity.get(c2),
        _ => false,
    }
}
