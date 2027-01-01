//! Canonical printers for the expression AST and the lowered core formula.
//!
//! * `Display for Expr` (and its leaf types) emits valid `.siv` surface syntax with the minimal
//!   parenthesization that `parse(print(e)) == e` (modulo spans) requires. Precedence follows the
//!   parser: `implies < or < and < not/quantifier < comparison < +/- < INT * x < primary`.
//! * `Display for CoreFormula` / `CoreTerm` emits one deterministic, fully parenthesized line per
//!   formula. It is the format of the `.core.txt` golden files, so changing it is a deliberate,
//!   reviewed act: re-bless the goldens (`SIV_BLESS=1`) in the same change.
//!
//! Neither printer ever shows source spans.

use crate::ast::{AggKind, Arg, ArithOp, Expr, ExprKind, Literal, QuantKind, VarDecl};
use crate::ir::{CoreFormula, CoreLit, CoreTerm};
use std::fmt::{self, Write};

// ---------------------------------------------------------------------------
// Leaf types
// ---------------------------------------------------------------------------

impl fmt::Display for CoreLit {
    /// Strings are quoted and escaped; an enum variant prints as `Metamodel.Enum.Variant`
    /// (always fully qualified, whatever form the source used).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreLit::String(s) => write_string_literal(f, s),
            CoreLit::Int(n) => write!(f, "{n}"),
            CoreLit::Bool(b) => write!(f, "{b}"),
            CoreLit::Enum {
                enum_canonical,
                variant,
            } => write!(f, "{enum_canonical}.{variant}"),
        }
    }
}

impl fmt::Display for Literal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Literal::String(s) => write_string_literal(f, s),
            Literal::Int(n) => write!(f, "{n}"),
            Literal::Bool(b) => write!(f, "{b}"),
            Literal::EnumRef(qi) => write!(f, "{}", qi.as_dotted()),
        }
    }
}

/// Writes `s` as a `.siv` string literal, re-escaping exactly the sequences the lexer decodes.
fn write_string_literal(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    f.write_char('"')?;
    for c in s.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\t' => f.write_str("\\t")?,
            '\r' => f.write_str("\\r")?,
            other => f.write_char(other)?,
        }
    }
    f.write_char('"')
}

impl fmt::Display for ArithOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ArithOp::Add => "+",
            ArithOp::Sub => "-",
        })
    }
}

impl fmt::Display for AggKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AggKind::Sum => "sum",
            AggKind::Min => "min",
            AggKind::Max => "max",
        })
    }
}

impl fmt::Display for QuantKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            QuantKind::Exists => "exists",
            QuantKind::Forall => "forall",
        })
    }
}

/// `name: Type`
impl fmt::Display for VarDecl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.ty.as_dotted())
    }
}

/// `value` or `name: value`
impl fmt::Display for Arg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(name) = &self.name {
            write!(f, "{name}: ")?;
        }
        write_expr(f, &self.value, PREC_LOWEST, true)
    }
}

// ---------------------------------------------------------------------------
// Surface syntax for `Expr`
// ---------------------------------------------------------------------------

const PREC_LOWEST: u8 = 0;
const PREC_IMPLIES: u8 = 1;
const PREC_OR: u8 = 2;
const PREC_AND: u8 = 3;
const PREC_NOT: u8 = 4; // `not` and the quantifiers
const PREC_CMP: u8 = 5;
const PREC_ARITH: u8 = 6;
const PREC_SCALE: u8 = 7;
const PREC_PRIMARY: u8 = 8;

fn precedence(kind: &ExprKind) -> u8 {
    match kind {
        ExprKind::Implies(..) => PREC_IMPLIES,
        ExprKind::Or(..) => PREC_OR,
        ExprKind::And(..) => PREC_AND,
        ExprKind::Not(_) | ExprKind::Quant { .. } | ExprKind::ExistsType(_) => PREC_NOT,
        ExprKind::CmpChain { .. } => PREC_CMP,
        ExprKind::Arith { .. } => PREC_ARITH,
        ExprKind::Scale { .. } | ExprKind::ParamScale { .. } => PREC_SCALE,
        ExprKind::Acyclic(_)
        | ExprKind::HasPrevious { .. }
        | ExprKind::Has { .. }
        | ExprKind::Count { .. }
        | ExprKind::Aggregate { .. }
        | ExprKind::FieldAccess { .. }
        | ExprKind::MethodCall { .. }
        | ExprKind::Call { .. }
        | ExprKind::Var(_)
        | ExprKind::List(_)
        | ExprKind::Literal(_) => PREC_PRIMARY,
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_expr(f, self, PREC_LOWEST, true)
    }
}

/// Writes `e`, parenthesizing it when its precedence is below `min_prec`, or when it is a
/// quantifier that is not in tail position. A following connective would
/// leave the quantifier's scope ambiguous.
/// `tail` is true when nothing but a closing delimiter or keyword follows `e` in the output.
fn write_expr(f: &mut fmt::Formatter<'_>, e: &Expr, min_prec: u8, tail: bool) -> fmt::Result {
    let greedy = matches!(e.kind, ExprKind::Quant { .. });
    if precedence(&e.kind) < min_prec || (greedy && !tail) {
        f.write_char('(')?;
        write_expr_inner(f, e, true)?;
        f.write_char(')')
    } else {
        write_expr_inner(f, e, tail)
    }
}

fn write_expr_inner(f: &mut fmt::Formatter<'_>, e: &Expr, tail: bool) -> fmt::Result {
    match &e.kind {
        // `implies` is right-associative: a same-level node is only allowed on the right.
        ExprKind::Implies(a, b) => {
            write_expr(f, a, PREC_OR, false)?;
            f.write_str(" implies ")?;
            write_expr(f, b, PREC_IMPLIES, tail)
        }
        // `or` and `and` are left-associative: a same-level node is only allowed on the left.
        ExprKind::Or(a, b) => {
            write_expr(f, a, PREC_OR, false)?;
            f.write_str(" or ")?;
            write_expr(f, b, PREC_AND, tail)
        }
        ExprKind::And(a, b) => {
            write_expr(f, a, PREC_AND, false)?;
            f.write_str(" and ")?;
            write_expr(f, b, PREC_NOT, tail)
        }
        ExprKind::Not(a) => {
            f.write_str("not ")?;
            write_expr(f, a, PREC_NOT, tail)
        }
        ExprKind::Quant { kind, vars, body } => {
            write!(f, "{kind} ")?;
            write_comma_separated(f, vars)?;
            f.write_str(" where ")?;
            write_expr(f, body, PREC_NOT, true)
        }
        ExprKind::CmpChain { first, rest } => {
            write_expr(f, first, PREC_ARITH, false)?;
            for (op, rhs) in rest {
                write!(f, " {op} ")?;
                write_expr(f, rhs, PREC_ARITH, false)?;
            }
            Ok(())
        }
        ExprKind::Arith { op, left, right } => {
            write_expr(f, left, PREC_ARITH, false)?;
            write!(f, " {op} ")?;
            write_expr(f, right, PREC_SCALE, false)
        }
        ExprKind::Scale { coeff, expr } => {
            write!(f, "{coeff} * ")?;
            write_expr(f, expr, PREC_PRIMARY, false)
        }
        ExprKind::ParamScale { param, expr } => {
            write!(f, "{param} * ")?;
            write_expr(f, expr, PREC_PRIMARY, false)
        }
        ExprKind::ExistsType(ty) => write!(f, "exists({ty})"),
        ExprKind::Acyclic(qi) => write!(f, "acyclic({})", qi.as_dotted()),
        ExprKind::HasPrevious { target, field } => write!(f, "has(previous.{target}.{field})"),
        ExprKind::Has { target, field } => write!(f, "has({target}.{field})"),
        ExprKind::Count { var, filter } => {
            write!(f, "count({var}")?;
            if let Some(filter) = filter {
                f.write_str(" where ")?;
                write_expr(f, filter, PREC_LOWEST, true)?;
            }
            f.write_char(')')
        }
        ExprKind::Aggregate {
            kind,
            value,
            var,
            filter,
        } => {
            write!(f, "{kind}(")?;
            write_expr(f, value, PREC_ARITH, false)?;
            write!(f, " for {var}")?;
            if let Some(filter) = filter {
                f.write_str(" where ")?;
                write_expr(f, filter, PREC_LOWEST, true)?;
            }
            f.write_char(')')
        }
        ExprKind::FieldAccess { target, field } => write!(f, "{target}.{field}"),
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            write!(f, "{receiver}.{method}(")?;
            write_comma_separated(f, args)?;
            f.write_char(')')
        }
        ExprKind::Call { callee, args } => {
            write!(f, "{}(", callee.as_dotted())?;
            write_comma_separated(f, args)?;
            f.write_char(')')
        }
        ExprKind::Var(name) => f.write_str(name),
        ExprKind::List(items) => {
            f.write_char('[')?;
            write_comma_separated(f, items)?;
            f.write_char(']')
        }
        ExprKind::Literal(lit) => write!(f, "{lit}"),
    }
}

fn write_comma_separated<T: fmt::Display>(f: &mut fmt::Formatter<'_>, items: &[T]) -> fmt::Result {
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{item}")?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Canonical form for `CoreFormula` / `CoreTerm`
//
//   formula :=  true | false
//            |  not <formula>
//            |  ( <formula> and <formula> [and ...] )      and()/or()/and(x)/or(x) for arity 0/1
//            |  ( <formula> or <formula> [or ...] )
//            |  ( <formula> -> <formula> )
//            |  forall <var>: <Type>. <formula>            parenthesized as an operand
//            |  exists <var>: <Type>. <formula>
//            |  <Relation>(<receiver>[, <arg>]*)
//            |  reaches(<from>, <to>, via: <Relation>[, avoiding: <Type>])
//            |  has(<var>.<field>)
//            |  ( <term> <op> <term> )
//   term    :=  <var>.<field> | <var> | <literal>
//            |  ( <term> +|- <term> )
//            |  <int> * <term>                              operand parenthesized if it is `*`
//            |  count(<var>: <Type>[ where <formula>])
//            |  sum|min|max(<term> for <var>: <Type>[ where <formula>])
//
// Every binary-like form carries its own parentheses, so no precedence has to be remembered.
// Literals use the surface syntax: strings are quoted and escaped; enum variants are printed
// fully qualified (`Metamodel.Enum.Variant`) because the core IR is canonical.
// ---------------------------------------------------------------------------

impl fmt::Display for CoreFormula {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_formula(f, self, false)
    }
}

impl fmt::Display for CoreTerm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_term(f, self, false)
    }
}

/// `operand` is true when `c` is an argument of `not`/`and`/`or`/`->`: a quantifier there would
/// otherwise extend over everything that follows it, so it is parenthesized.
fn write_formula(f: &mut fmt::Formatter<'_>, c: &CoreFormula, operand: bool) -> fmt::Result {
    match c {
        CoreFormula::BoolLit(b) => write!(f, "{b}"),
        CoreFormula::Not(inner) => {
            f.write_str("not ")?;
            write_formula(f, inner, true)
        }
        CoreFormula::And(items) => write_nary(f, "and", items),
        CoreFormula::Or(items) => write_nary(f, "or", items),
        CoreFormula::Implies(a, b) => {
            f.write_char('(')?;
            write_formula(f, a, true)?;
            f.write_str(" -> ")?;
            write_formula(f, b, true)?;
            f.write_char(')')
        }
        CoreFormula::Forall { var, ty, body } => write_quant(f, "forall", var, ty, body, operand),
        CoreFormula::Exists { var, ty, body } => write_quant(f, "exists", var, ty, body, operand),
        CoreFormula::Rel {
            name,
            receiver,
            args,
        } => {
            write!(f, "{name}({receiver}")?;
            for a in args {
                write!(f, ", {a}")?;
            }
            f.write_char(')')
        }
        CoreFormula::Reaches {
            from,
            to,
            via,
            avoiding,
        } => {
            write!(f, "reaches({from}, {to}, via: {via}")?;
            if let Some(av) = avoiding {
                write!(f, ", avoiding: {av}")?;
            }
            f.write_char(')')
        }
        CoreFormula::Temporal { var, check } => match check {
            crate::ir::TemporalCheck::HasCurrent => write!(f, "exists({var})"),
            crate::ir::TemporalCheck::HasPrevious => write!(f, "exists(previous.{var})"),
            crate::ir::TemporalCheck::Modified => write!(f, "modified({var})"),
        },
        CoreFormula::HasPrevious { var, field } => write!(f, "has(previous.{var}.{field})"),
        CoreFormula::Has { var, field } => write!(f, "has({var}.{field})"),
        CoreFormula::Cmp { op, left, right } if op.is_text() => {
            write!(f, "{op}(")?;
            write_term(f, left, false)?;
            f.write_str(", ")?;
            write_term(f, right, false)?;
            f.write_char(')')
        }
        CoreFormula::Cmp { op, left, right } => {
            f.write_char('(')?;
            write_term(f, left, false)?;
            write!(f, " {op} ")?;
            write_term(f, right, false)?;
            f.write_char(')')
        }
    }
}

fn write_quant(
    f: &mut fmt::Formatter<'_>,
    keyword: &str,
    var: &str,
    ty: &str,
    body: &CoreFormula,
    operand: bool,
) -> fmt::Result {
    if operand {
        f.write_char('(')?;
    }
    write!(f, "{keyword} {var}: {ty}. ")?;
    write_formula(f, body, false)?;
    if operand {
        f.write_char(')')?;
    }
    Ok(())
}

/// Arity 0 and 1 have no infix form; they print as `and()`, `or(x)` so they stay distinguishable
/// from `true`/`false` and from the bare operand.
fn write_nary(f: &mut fmt::Formatter<'_>, word: &str, items: &[CoreFormula]) -> fmt::Result {
    if items.len() < 2 {
        write!(f, "{word}(")?;
        for item in items {
            write_formula(f, item, false)?;
        }
        return f.write_char(')');
    }
    f.write_char('(')?;
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            write!(f, " {word} ")?;
        }
        write_formula(f, item, true)?;
    }
    f.write_char(')')
}

/// `scale_operand` is true for the operand of `INT * <term>`, where a nested scale needs parens.
fn write_term(f: &mut fmt::Formatter<'_>, t: &CoreTerm, scale_operand: bool) -> fmt::Result {
    match t {
        CoreTerm::PreviousAttr { var, field } => write!(f, "previous.{var}.{field}"),
        CoreTerm::Attr { var, field } => write!(f, "{var}.{field}"),
        CoreTerm::Var(v) => f.write_str(v),
        CoreTerm::Literal(lit) => write!(f, "{lit}"),
        CoreTerm::Arith { op, left, right } => {
            f.write_char('(')?;
            write_term(f, left, false)?;
            write!(f, " {op} ")?;
            write_term(f, right, false)?;
            f.write_char(')')
        }
        CoreTerm::Scale { coeff, term } => {
            if scale_operand {
                f.write_char('(')?;
            }
            write!(f, "{coeff} * ")?;
            write_term(f, term, true)?;
            if scale_operand {
                f.write_char(')')?;
            }
            Ok(())
        }
        CoreTerm::Count { var, ty, filter } => {
            write!(f, "count({var}: {ty}")?;
            write_filter(f, filter.as_deref())?;
            f.write_char(')')
        }
        CoreTerm::Aggregate {
            kind,
            value,
            var,
            ty,
            filter,
        } => {
            write!(f, "{kind}(")?;
            write_term(f, value, false)?;
            write!(f, " for {var}: {ty}")?;
            write_filter(f, filter.as_deref())?;
            f.write_char(')')
        }
    }
}

fn write_filter(f: &mut fmt::Formatter<'_>, filter: Option<&CoreFormula>) -> fmt::Result {
    if let Some(filter) = filter {
        f.write_str(" where ")?;
        write_formula(f, filter, false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Span;
    use crate::ast::QualIdent;
    use crate::ir::CoreCmpOp;

    fn s(x: &str) -> String {
        x.to_string()
    }

    fn attr(var: &str, field: &str) -> CoreTerm {
        CoreTerm::Attr {
            var: s(var),
            field: s(field),
        }
    }

    fn cmp(op: CoreCmpOp, left: CoreTerm, right: CoreTerm) -> CoreFormula {
        CoreFormula::Cmp { op, left, right }
    }

    fn rel(name: &str, receiver: &str, arg: &str) -> CoreFormula {
        CoreFormula::Rel {
            name: s(name),
            receiver: s(receiver),
            args: vec![s(arg)],
        }
    }

    fn forall(var: &str, ty: &str, body: CoreFormula) -> CoreFormula {
        CoreFormula::Forall {
            var: s(var),
            ty: s(ty),
            body: Box::new(body),
        }
    }

    fn expr(kind: ExprKind) -> Expr {
        Expr {
            kind,
            span: Span::default(),
        }
    }

    fn var(name: &str) -> Expr {
        expr(ExprKind::Var(s(name)))
    }

    #[test]
    fn core_formula_canonical_form() {
        let f = forall(
            "w",
            "M.Worker",
            CoreFormula::Implies(
                Box::new(rel("M.Worker.fronts", "g", "w")),
                Box::new(cmp(
                    CoreCmpOp::Lt,
                    attr("w", "timeout_ms"),
                    attr("g", "timeout_ms"),
                )),
            ),
        );
        assert_eq!(
            f.to_string(),
            "forall w: M.Worker. (M.Worker.fronts(g, w) -> (w.timeout_ms < g.timeout_ms))"
        );
    }

    #[test]
    fn core_quantifier_operands_are_parenthesized_but_bodies_are_not() {
        let inner = CoreFormula::Exists {
            var: s("c"),
            ty: s("M.Col"),
            body: Box::new(CoreFormula::BoolLit(true)),
        };
        let f = CoreFormula::And(vec![
            inner.clone(),
            CoreFormula::Not(Box::new(inner.clone())),
        ]);
        assert_eq!(
            f.to_string(),
            "((exists c: M.Col. true) and not (exists c: M.Col. true))"
        );
        assert_eq!(
            forall("t", "M.T", inner).to_string(),
            "forall t: M.T. exists c: M.Col. true"
        );
    }

    #[test]
    fn core_degenerate_arities_stay_distinguishable() {
        let leaf = CoreFormula::BoolLit(true);
        assert_eq!(CoreFormula::And(vec![]).to_string(), "and()");
        assert_eq!(CoreFormula::Or(vec![]).to_string(), "or()");
        assert_eq!(CoreFormula::Or(vec![leaf.clone()]).to_string(), "or(true)");
        assert_eq!(
            CoreFormula::And(vec![leaf.clone(), leaf.clone(), leaf]).to_string(),
            "(true and true and true)"
        );
    }

    #[test]
    fn core_terms_literals_and_aggregates() {
        let lit = CoreTerm::Literal;
        let f = CoreFormula::And(vec![
            cmp(
                CoreCmpOp::Eq,
                attr("x", "path"),
                lit(CoreLit::String(s("a.b \"q\"\n"))),
            ),
            cmp(
                CoreCmpOp::Ne,
                attr("x", "color"),
                lit(CoreLit::Enum {
                    enum_canonical: s("Palette.Color"),
                    variant: s("Red"),
                }),
            ),
            cmp(
                CoreCmpOp::Ge,
                CoreTerm::Scale {
                    coeff: -2,
                    term: Box::new(CoreTerm::Scale {
                        coeff: 3,
                        term: Box::new(CoreTerm::Var(s("x"))),
                    }),
                },
                CoreTerm::Arith {
                    op: ArithOp::Sub,
                    left: Box::new(lit(CoreLit::Int(-1))),
                    right: Box::new(CoreTerm::Count {
                        var: s("y"),
                        ty: s("M.Y"),
                        filter: Some(Box::new(CoreFormula::Has {
                            var: s("y"),
                            field: s("f"),
                        })),
                    }),
                },
            ),
        ]);
        assert_eq!(
            f.to_string(),
            "((x.path == \"a.b \\\"q\\\"\\n\") and (x.color != Palette.Color.Red) \
             and (-2 * (3 * x) >= (-1 - count(y: M.Y where has(y.f)))))"
        );
        let agg = CoreTerm::Aggregate {
            kind: AggKind::Max,
            value: Box::new(attr("e", "cost")),
            var: s("e"),
            ty: s("M.Edge"),
            filter: None,
        };
        assert_eq!(agg.to_string(), "max(e.cost for e: M.Edge)");
        let reach = CoreFormula::Reaches {
            from: s("a"),
            to: s("b"),
            via: s("M.N.calls"),
            avoiding: Some(s("M.Auth")),
        };
        assert_eq!(
            reach.to_string(),
            "reaches(a, b, via: M.N.calls, avoiding: M.Auth)"
        );
    }

    #[test]
    fn expr_parenthesizes_only_where_precedence_requires() {
        let and = |a, b| expr(ExprKind::And(Box::new(a), Box::new(b)));
        let or = |a, b| expr(ExprKind::Or(Box::new(a), Box::new(b)));
        let not = |a| expr(ExprKind::Not(Box::new(a)));
        assert_eq!(
            and(or(var("a"), var("b")), var("c")).to_string(),
            "(a or b) and c"
        );
        assert_eq!(
            or(var("a"), and(var("b"), var("c"))).to_string(),
            "a or b and c"
        );
        assert_eq!(
            or(var("a"), or(var("b"), var("c"))).to_string(),
            "a or (b or c)"
        );
        assert_eq!(not(and(var("a"), var("b"))).to_string(), "not (a and b)");
    }

    #[test]
    fn expr_quantifier_is_parenthesized_unless_in_tail_position() {
        let quant = expr(ExprKind::Quant {
            kind: QuantKind::Exists,
            vars: vec![VarDecl {
                name: s("x"),
                ty: QualIdent::new(vec![s("T")], Span::default()),
                span: Span::default(),
            }],
            body: Box::new(var("p")),
        });
        let and = |a, b| expr(ExprKind::And(Box::new(a), Box::new(b)));
        assert_eq!(quant.to_string(), "exists x: T where p");
        assert_eq!(
            and(var("a"), quant.clone()).to_string(),
            "a and exists x: T where p"
        );
        assert_eq!(
            and(quant, var("a")).to_string(),
            "(exists x: T where p) and a"
        );
    }

    #[test]
    fn expr_literals_are_surface_syntax() {
        let l = |lit| expr(ExprKind::Literal(lit));
        assert_eq!(
            l(Literal::String(s("a.b\"c\\d\n\t\r"))).to_string(),
            "\"a.b\\\"c\\\\d\\n\\t\\r\""
        );
        assert_eq!(l(Literal::Int(-7)).to_string(), "-7");
        assert_eq!(l(Literal::Bool(false)).to_string(), "false");
        let list = expr(ExprKind::List(vec![
            Literal::Int(1),
            Literal::String(s("x.y")),
            Literal::EnumRef(QualIdent::new(vec![s("A"), s("B")], Span::default())),
        ]));
        assert_eq!(list.to_string(), "[1, \"x.y\", A.B]");
    }
}
