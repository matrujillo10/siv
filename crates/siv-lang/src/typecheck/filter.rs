//! The language of binder and exception `where` filters.
//!
//! Filters are matched against *raw extractor attributes*, one entity at a time, by a dedicated
//! evaluator (`siv_runner::eval_attr_filter`). They are therefore a strict sublanguage of rule
//! formulas: there are no other entities to quantify over, no relations, and no aggregates.
//! [`filter_shape_errors`] is the single definition of that sublanguage. The type checker uses it
//! to reject anything else with a diagnostic, and the evaluator re-checks it before running, so
//! a construct the evaluator cannot run can never be silently evaluated to `false`.
//!
//! Supported (the evaluator implements exactly this):
//!
//! * boolean connectives `and`, `or`, `not` and the literals `true` / `false`;
//! * `has(x.f)` and literal `starts_with`, `ends_with`, `contains` on a raw String field;
//! * comparison chains `==`, `!=`, `<`, `<=`, `>`, `>=` (`a < b < c` means `a < b and b < c`) and
//!   `x in [a, b, ...]` with a non-empty literal list;
//! * comparison operands: attribute names (bare `f` or `x.f`), `String` / `Int` / `Bool` literals,
//!   enum references, `+` / `-` and integer scaling `k * e` over `Int` operands, and any boolean
//!   expression above (so `has(x.f) == false` and `(a > 1) == (b > 1)` work like in rules).
//!
//! Not supported: `forall` / `exists`, `count`, `sum` / `min` / `max`, `acyclic`, relation atoms
//! and `reaches`, predicate calls, `implies`, bare attributes used as conditions (write
//! `f == true`), and list literals anywhere but the right-hand side of `in`.

use crate::error::LangError;
use siv_ir::ast::{CmpOp, Expr, ExprKind, Literal};
use siv_ir::ir::CoreCmpOp;

/// Recognize the same raw predicate in the validator, producer resolver
/// and projector. Rule calls may use parameters, raw filters have none.
pub fn text_filter(expr: &Expr) -> Option<(CoreCmpOp, &str, &str)> {
    let ExprKind::Call { callee, args } = &expr.kind else {
        return None;
    };
    let op = CoreCmpOp::text_predicate(&callee.as_dotted())?;
    let [attr, needle] = args.as_slice() else {
        return None;
    };
    if attr.name.is_some() || needle.name.is_some() {
        return None;
    }
    let (ExprKind::Var(field) | ExprKind::FieldAccess { field, .. }) = &attr.value.kind else {
        return None;
    };
    let ExprKind::Literal(Literal::String(pattern)) = &needle.value.kind else {
        return None;
    };
    Some((op, field, pattern))
}

/// For equality with a compound Boolean filter, return the other operand.
/// The projector coerces missing operands on these links, so both schema
/// checks must reject comparisons to a directly read optional Boolean.
pub fn filter_formula_peer<'a>(op: CmpOp, lhs: &'a Expr, rhs: &'a Expr) -> Option<&'a Expr> {
    let formula = |expr: &Expr| {
        matches!(
            expr.kind,
            ExprKind::Or(..)
                | ExprKind::And(..)
                | ExprKind::Not(_)
                | ExprKind::Has { .. }
                | ExprKind::Call { .. }
                | ExprKind::CmpChain { .. }
        )
    };
    if !matches!(op, CmpOp::Eq | CmpOp::Ne) {
        None
    } else if formula(rhs) {
        Some(lhs)
    } else if formula(lhs) {
        Some(rhs)
    } else {
        None
    }
}

/// Every problem that keeps `expr` from being a valid binder / exception filter, in source order.
pub fn filter_shape_errors(expr: &Expr) -> Vec<LangError> {
    let mut errors = Vec::new();
    condition(expr, &mut errors);
    errors
}

const ONLY: &str = "binder and exception filters are matched against raw extractor attributes and only support attribute comparisons (==, !=, <, <=, >, >=, in [..]), boolean connectives (and, or, not), has(), starts_with(), ends_with(), contains(), + / - / integer scaling on Int attributes, and true / false";

fn reject(errors: &mut Vec<LangError>, expr: &Expr, what: &str, hint: &str) {
    errors.push(LangError::Type {
        span: expr.span.clone(),
        message: format!("{what} is not supported in binder or exception filters; {hint}"),
    });
}

/// Rejects the constructs that are never valid anywhere in a filter. Returns `true` when `expr`
/// was one of them (and has been reported).
fn reject_unsupported_kind(expr: &Expr, errors: &mut Vec<LangError>) -> bool {
    match &expr.kind {
        ExprKind::Implies(..) => reject(errors, expr, "'implies'", "write 'not A or B' instead"),
        ExprKind::HasPrevious { .. } => reject(errors, expr, "'has(previous...)'", ONLY),
        ExprKind::ExistsType(_) => reject(errors, expr, "'exists' quantifier", ONLY),
        ExprKind::ParamScale { .. } => reject(
            errors,
            expr,
            "a named coefficient",
            "use an integer literal as the coefficient",
        ),
        ExprKind::Quant { kind, .. } => reject(errors, expr, &format!("'{kind}' quantifier"), ONLY),
        ExprKind::Count { .. } => reject(errors, expr, "'count'", ONLY),
        ExprKind::Aggregate { kind, .. } => {
            reject(errors, expr, &format!("'{kind}' aggregate"), ONLY)
        }
        ExprKind::Acyclic(_) => reject(errors, expr, "'acyclic'", ONLY),
        ExprKind::MethodCall { method, .. } if method == "reaches" => {
            reject(errors, expr, "'reaches'", ONLY)
        }
        ExprKind::MethodCall {
            receiver, method, ..
        } => reject(
            errors,
            expr,
            &format!("relation atom '{receiver}.{method}(..)'"),
            ONLY,
        ),
        ExprKind::Call { callee, .. }
            if CoreCmpOp::text_predicate(&callee.as_dotted()).is_some() =>
        {
            if text_filter(expr).is_some() {
                return false;
            }
            reject(
                errors,
                expr,
                &format!("invalid '{callee}' call"),
                "use a raw String attribute and a literal String pattern",
            );
        }
        ExprKind::Call { callee, .. } => reject(
            errors,
            expr,
            &format!("predicate call '{callee}(..)'"),
            ONLY,
        ),
        _ => return false,
    }
    true
}

/// `expr` in a position that must be a condition (the filter itself, an operand of `and` / `or` /
/// `not`).
fn condition(expr: &Expr, errors: &mut Vec<LangError>) {
    if reject_unsupported_kind(expr, errors) {
        return;
    }
    match &expr.kind {
        ExprKind::Or(a, b) | ExprKind::And(a, b) => {
            condition(a, errors);
            condition(b, errors);
        }
        ExprKind::Not(a) => condition(a, errors),
        ExprKind::Literal(Literal::Bool(_)) | ExprKind::Has { .. } | ExprKind::Call { .. } => {}
        ExprKind::CmpChain { first, rest } => comparison(first, rest, errors),
        ExprKind::Var(name) => reject(
            errors,
            expr,
            &format!("attribute '{name}' used as a condition"),
            &format!("compare it explicitly, e.g. '{name} == true'"),
        ),
        ExprKind::FieldAccess { target, field } => reject(
            errors,
            expr,
            &format!("'{target}.{field}' used as a condition"),
            &format!("compare it explicitly, e.g. '{target}.{field} == true'"),
        ),
        ExprKind::Literal(_)
        | ExprKind::List(_)
        | ExprKind::Arith { .. }
        | ExprKind::Scale { .. } => reject(errors, expr, "a value used as a condition", ONLY),
        // Everything else was reported by `reject_unsupported_kind`.
        _ => {}
    }
}

fn is_ordering(op: CmpOp) -> bool {
    matches!(op, CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LitKind {
    String,
    Int,
    Bool,
    Enum,
}

impl LitKind {
    fn of_literal(lit: &Literal) -> Self {
        match lit {
            Literal::String(_) => Self::String,
            Literal::Int(_) => Self::Int,
            Literal::Bool(_) => Self::Bool,
            Literal::EnumRef(_) => Self::Enum,
        }
    }

    fn of_operand(expr: &Expr) -> Option<Self> {
        match &expr.kind {
            ExprKind::Literal(lit) => Some(Self::of_literal(lit)),
            ExprKind::Arith { .. } | ExprKind::Scale { .. } => Some(Self::Int),
            ExprKind::Or(..)
            | ExprKind::And(..)
            | ExprKind::Not(_)
            | ExprKind::Has { .. }
            | ExprKind::Call { .. }
            | ExprKind::CmpChain { .. } => Some(Self::Bool),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::String => "String",
            Self::Int => "Int",
            Self::Bool => "Bool",
            Self::Enum => "enum",
        }
    }
}

fn comparison(first: &Expr, rest: &[(CmpOp, Expr)], errors: &mut Vec<LangError>) {
    // Operand `k` sits between `rest[k - 1].0` and `rest[k].0`.
    for k in 0..=rest.len() {
        let operand_expr = if k == 0 { first } else { &rest[k - 1].1 };
        let prev_op = k.checked_sub(1).map(|j| rest[j].0);
        let next_op = rest.get(k).map(|(op, _)| *op);
        if prev_op == Some(CmpOp::In) {
            let lhs_expr = if k == 1 { first } else { &rest[k - 2].1 };
            let lhs_kind = LitKind::of_operand(lhs_expr);
            match &operand_expr.kind {
                ExprKind::List(lits) if lits.is_empty() => errors.push(LangError::Type {
                    span: operand_expr.span.clone(),
                    message: "empty list literal is not allowed".to_string(),
                }),
                ExprKind::List(lits) => {
                    let first_kind = LitKind::of_literal(&lits[0]);
                    let mut mixed = false;
                    for lit in &lits[1..] {
                        let k = LitKind::of_literal(lit);
                        if k != first_kind {
                            errors.push(LangError::Type {
                                span: operand_expr.span.clone(),
                                message: format!(
                                    "heterogeneous list literal in filter: expected {} literal, found {} literal",
                                    first_kind.name(),
                                    k.name()
                                ),
                            });
                            mixed = true;
                            break;
                        }
                    }
                    if !mixed
                        && let Some(lk) = lhs_kind
                        && lk != first_kind
                    {
                        errors.push(LangError::Type {
                            span: lhs_expr.span.merge(&operand_expr.span),
                            message: format!(
                                "incompatible types for 'in' in filter: cannot test membership of {} in [{}]",
                                lk.name(),
                                first_kind.name()
                            ),
                        });
                    }
                }
                _ => errors.push(LangError::Type {
                    span: operand_expr.span.clone(),
                    message: "right-hand side of 'in' must be a list literal".to_string(),
                }),
            }
            if next_op.is_some() {
                errors.push(LangError::Type {
                    span: operand_expr.span.clone(),
                    message: "'in [..]' cannot be followed by another comparison in a filter"
                        .to_string(),
                });
            }
            continue;
        }
        let int_only = prev_op.is_some_and(is_ordering) || next_op.is_some_and(is_ordering);
        operand(operand_expr, int_only, errors);
    }
}

/// `expr` as an operand of a comparison. Boolean-valued expressions are operands of `==` / `!=`
/// only; ordering and arithmetic need `Int` operands.
fn operand(expr: &Expr, int_only: bool, errors: &mut Vec<LangError>) {
    if reject_unsupported_kind(expr, errors) {
        return;
    }
    match &expr.kind {
        ExprKind::Literal(lit) if int_only && !matches!(lit, Literal::Int(_)) => {
            errors.push(LangError::Type {
                span: expr.span.clone(),
                message: format!(
                    "expected an Int literal as operand of '<', '<=', '>', '>=', '+', '-' or integer scaling in a filter, found {} literal",
                    LitKind::of_literal(lit).name()
                ),
            });
        }
        ExprKind::Var(_) | ExprKind::FieldAccess { .. } | ExprKind::Literal(_) => {}
        ExprKind::Arith { left, right, .. } => {
            operand(left, true, errors);
            operand(right, true, errors);
        }
        ExprKind::Scale { expr: inner, .. } => operand(inner, true, errors),
        ExprKind::Or(..)
        | ExprKind::And(..)
        | ExprKind::Not(_)
        | ExprKind::Has { .. }
        | ExprKind::Call { .. }
        | ExprKind::CmpChain { .. } => {
            if int_only {
                errors.push(LangError::Type {
                    span: expr.span.clone(),
                    message: "a boolean expression cannot be an operand of '<', '<=', '>', '>=', '+', '-' or integer scaling in a filter".to_string(),
                });
            } else {
                condition(expr, errors);
            }
        }
        ExprKind::List(_) => errors.push(LangError::Type {
            span: expr.span.clone(),
            message: "a list literal is only valid as the right-hand side of 'in' in a filter"
                .to_string(),
        }),
        // Reported by `reject_unsupported_kind`.
        _ => {}
    }
}
