use crate::Span;
use crate::governance::GovernanceDecl;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::hash::{Hash, Hasher};

/// A qualified identifier such as `DataModel.Table` or `multi_tenant.require_column`.
/// Equality and hashing are structural (`parts` only) so source spans never affect map lookups.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualIdent {
    pub parts: Vec<String>,
    pub span: Span,
}

impl PartialEq for QualIdent {
    fn eq(&self, other: &Self) -> bool {
        self.parts == other.parts
    }
}

impl Eq for QualIdent {}

impl Hash for QualIdent {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts.hash(state);
    }
}

impl QualIdent {
    pub fn new(parts: Vec<String>, span: Span) -> Self {
        Self { parts, span }
    }

    pub fn as_dotted(&self) -> String {
        self.parts.join(".")
    }

    pub fn last(&self) -> &str {
        self.parts.last().map(String::as_str).unwrap_or("")
    }
}

impl fmt::Display for QualIdent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_dotted())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SivFile {
    pub path: String,
    pub declarations: Vec<Declaration>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Declaration {
    Metamodel(MetamodelDecl),
    Predicate(PredicateDecl),
    Rule(RuleDecl),
    OpaqueRule(OpaqueRuleDecl),
    Ruleset(RulesetDecl),
    Binder(BinderDecl),
    Exceptions(ExceptionsDecl),
    Scenario(ScenarioDecl),
    Governance(GovernanceDecl),
}

// --- Metamodel ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetamodelDecl {
    pub name: String,
    pub members: Vec<MetamodelMember>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetamodelMember {
    Enum(EnumDecl),
    Entity(EntityDecl),
    Subset(SubsetDecl),
    Relation(RelationDecl),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumDecl {
    pub name: String,
    pub variants: Vec<String>,
    /// Source span of each entry in `variants` (same order), used to point diagnostics at the
    /// offending variant. Empty for hand-built declarations.
    #[serde(default)]
    pub variant_spans: Vec<Span>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityDecl {
    pub name: String,
    pub fields: Vec<FieldDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldDecl {
    pub name: String,
    pub ty: TypeRef,
    #[serde(default)]
    pub optional: bool,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PrimType {
    String,
    Int,
    Bool,
}

impl fmt::Display for PrimType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrimType::String => f.write_str("String"),
            PrimType::Int => f.write_str("Int"),
            PrimType::Bool => f.write_str("Bool"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeRef {
    Prim(PrimType),
    Named(QualIdent),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsetDecl {
    pub name: String,
    pub parent: QualIdent,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationDecl {
    pub receiver: QualIdent,
    pub name: String,
    pub params: Vec<QualIdent>,
    pub span: Span,
}

// --- Predicate ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PredicateDecl {
    pub name: String,
    pub params: Vec<VarDecl>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VarDecl {
    pub name: String,
    pub ty: QualIdent,
    pub span: Span,
}

// --- Rules ---

/// A per-finding ceiling on one required integer of a top-level subject.
/// This policy is evaluated after the ordinary invariant on current facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineLimit {
    pub variable: String,
    pub field: String,
}

impl BaselineLimit {
    pub fn path(&self) -> String {
        format!("{}.{}", self.variable, self.field)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleDecl {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub temporal: bool,
    pub name: QualIdent,
    pub params: Vec<ParamDecl>,
    pub metamodels: Vec<QualIdent>,
    pub summary: String,
    pub docs: String,
    /// Only the author of a rule can make its violations eligible for a project baseline.
    #[serde(default)]
    pub allow_baseline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_limit: Option<BaselineLimit>,
    pub invariant: InvariantBlock,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpaqueRuleDecl {
    pub name: QualIdent,
    pub metamodels: Vec<QualIdent>,
    pub summary: String,
    pub reason: String,
    pub docs: String,
    /// Only the author of a rule can make its violations eligible for a project baseline.
    #[serde(default)]
    pub allow_baseline: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParamDecl {
    pub name: String,
    pub ty: PrimType,
    pub default: Option<Literal>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InvariantKind {
    Assert,
    Forbid,
    /// An explicitly one-sided rule. Every matching tuple violates.
    Prohibition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantBlock {
    pub vars: Vec<VarDecl>,
    pub when: Option<Expr>,
    pub kind: InvariantKind,
    pub body: Expr,
    pub span: Span,
}

// --- Expressions ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuantKind {
    Exists,
    Forall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
}

impl fmt::Display for CmpOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CmpOp::Eq => f.write_str("=="),
            CmpOp::Ne => f.write_str("!="),
            CmpOp::Lt => f.write_str("<"),
            CmpOp::Le => f.write_str("<="),
            CmpOp::Gt => f.write_str(">"),
            CmpOp::Ge => f.write_str(">="),
            CmpOp::In => f.write_str("in"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArithOp {
    Add,
    Sub,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AggKind {
    Sum,
    Min,
    Max,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arg {
    pub name: Option<String>,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Literal {
    String(String),
    Int(i64),
    Bool(bool),
    EnumRef(QualIdent),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    /// Returns a deterministic structural key independent of source `Span`s,
    /// suitable for comparing filters across different `.siv` files.
    pub fn structural_key(&self) -> String {
        let mut out = String::new();
        write_expr_key(self, &mut out);
        out
    }
}

fn write_lit_key(lit: &Literal, out: &mut String) {
    match lit {
        Literal::String(s) => {
            out.push_str("S(");
            out.push_str(&serde_json::to_string(s).unwrap_or_default());
            out.push(')');
        }
        Literal::Int(n) => {
            out.push_str("I(");
            out.push_str(&n.to_string());
            out.push(')');
        }
        Literal::Bool(b) => {
            out.push_str(if *b { "B(true)" } else { "B(false)" });
        }
        Literal::EnumRef(qi) => {
            out.push_str("E(");
            out.push_str(&qi.as_dotted());
            out.push(')');
        }
    }
}

fn write_arg_key(arg: &Arg, out: &mut String) {
    if let Some(name) = &arg.name {
        out.push_str(name);
        out.push(':');
    }
    write_expr_key(&arg.value, out);
}

fn write_expr_key(expr: &Expr, out: &mut String) {
    match &expr.kind {
        ExprKind::Or(a, b) => {
            out.push_str("Or(");
            write_expr_key(a, out);
            out.push(',');
            write_expr_key(b, out);
            out.push(')');
        }
        ExprKind::And(a, b) => {
            out.push_str("And(");
            write_expr_key(a, out);
            out.push(',');
            write_expr_key(b, out);
            out.push(')');
        }
        ExprKind::Implies(a, b) => {
            out.push_str("Implies(");
            write_expr_key(a, out);
            out.push(',');
            write_expr_key(b, out);
            out.push(')');
        }
        ExprKind::Not(a) => {
            out.push_str("Not(");
            write_expr_key(a, out);
            out.push(')');
        }
        ExprKind::Quant { kind, vars, body } => {
            out.push_str(match kind {
                QuantKind::Forall => "Forall(",
                QuantKind::Exists => "Exists(",
            });
            for (i, v) in vars.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&v.name);
                out.push(':');
                out.push_str(&v.ty.as_dotted());
            }
            out.push(';');
            write_expr_key(body, out);
            out.push(')');
        }
        ExprKind::CmpChain { first, rest } => {
            out.push_str("Cmp(");
            write_expr_key(first, out);
            for (op, rhs) in rest {
                out.push(',');
                out.push_str(&op.to_string());
                out.push(',');
                write_expr_key(rhs, out);
            }
            out.push(')');
        }
        ExprKind::Arith { op, left, right } => {
            out.push_str("Arith(");
            out.push_str(match op {
                ArithOp::Add => "+,",
                ArithOp::Sub => "-,",
            });
            write_expr_key(left, out);
            out.push(',');
            write_expr_key(right, out);
            out.push(')');
        }
        ExprKind::Scale { coeff, expr } => {
            out.push_str("Scale(");
            out.push_str(&coeff.to_string());
            out.push(',');
            write_expr_key(expr, out);
            out.push(')');
        }
        ExprKind::ParamScale { param, expr } => {
            out.push_str("ParamScale(");
            out.push_str(param);
            out.push(',');
            write_expr_key(expr, out);
            out.push(')');
        }
        ExprKind::ExistsType(qi) => {
            out.push_str("ExistsType(");
            out.push_str(&qi.as_dotted());
            out.push(')');
        }
        ExprKind::Acyclic(qi) => {
            out.push_str("Acyclic(");
            out.push_str(&qi.as_dotted());
            out.push(')');
        }
        ExprKind::HasPrevious { target, field } | ExprKind::Has { target, field } => {
            out.push_str(if matches!(expr.kind, ExprKind::HasPrevious { .. }) {
                "HasPrevious("
            } else {
                "Has("
            });
            out.push_str(target);
            out.push('.');
            out.push_str(field);
            out.push(')');
        }
        ExprKind::Count { var, filter } => {
            out.push_str("Count(");
            out.push_str(&var.name);
            out.push(':');
            out.push_str(&var.ty.as_dotted());
            if let Some(f) = filter {
                out.push(';');
                write_expr_key(f, out);
            }
            out.push(')');
        }
        ExprKind::Aggregate {
            kind,
            value,
            var,
            filter,
        } => {
            out.push_str(match kind {
                AggKind::Sum => "Sum(",
                AggKind::Min => "Min(",
                AggKind::Max => "Max(",
            });
            write_expr_key(value, out);
            out.push(';');
            out.push_str(&var.name);
            out.push(':');
            out.push_str(&var.ty.as_dotted());
            if let Some(f) = filter {
                out.push(';');
                write_expr_key(f, out);
            }
            out.push(')');
        }
        ExprKind::FieldAccess { target, field } => {
            out.push_str("Field(");
            out.push_str(target);
            out.push('.');
            out.push_str(field);
            out.push(')');
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            out.push_str("Method(");
            out.push_str(receiver);
            out.push('.');
            out.push_str(method);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_arg_key(a, out);
            }
            out.push_str("))");
        }
        ExprKind::Call { callee, args } => {
            out.push_str("Call(");
            out.push_str(&callee.as_dotted());
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_arg_key(a, out);
            }
            out.push_str("))");
        }
        ExprKind::Var(v) => {
            out.push_str("Var(");
            out.push_str(v);
            out.push(')');
        }
        ExprKind::List(items) => {
            out.push_str("List[");
            for (i, it) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_lit_key(it, out);
            }
            out.push(']');
        }
        ExprKind::Literal(lit) => write_lit_key(lit, out),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExprKind {
    /// `A implies B` (right-associative; lowest-precedence boolean operator).
    Implies(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Quant {
        kind: QuantKind,
        vars: Vec<VarDecl>,
        body: Box<Expr>,
    },
    /// Chained comparisons like `a < b < c` stored as `first` + `[(op, rhs), ...]`.
    CmpChain {
        first: Box<Expr>,
        rest: Vec<(CmpOp, Expr)>,
    },
    Arith {
        op: ArithOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// Linear integer scaling `const * expr`.
    Scale {
        coeff: i64,
        expr: Box<Expr>,
    },
    /// A rule's Int parameter is a constant once instantiated.
    ParamScale {
        param: String,
        expr: Box<Expr>,
    },
    /// `exists(T)` has no user-visible bound variable.
    ExistsType(QualIdent),
    Acyclic(QualIdent),
    HasPrevious {
        target: String,
        field: String,
    },
    Has {
        target: String,
        field: String,
    },
    Count {
        var: VarDecl,
        filter: Option<Box<Expr>>,
    },
    Aggregate {
        kind: AggKind,
        value: Box<Expr>,
        var: VarDecl,
        filter: Option<Box<Expr>>,
    },
    FieldAccess {
        target: String,
        field: String,
    },
    MethodCall {
        receiver: String,
        method: String,
        args: Vec<Arg>,
    },
    Call {
        callee: QualIdent,
        args: Vec<Arg>,
    },
    Var(String),
    List(Vec<Literal>),
    Literal(Literal),
}

// --- Composition: Ruleset, Binder, Exceptions ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesetDecl {
    pub name: String,
    pub uses: Vec<UseItem>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UseItem {
    pub rule: QualIdent,
    pub args: Vec<(String, Literal, Span)>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinderDecl {
    pub name: String,
    pub items: Vec<BinderItem>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinderItem {
    Import(ImportItem),
    Override(OverrideItem),
    Bind(BindItem),
    BindRelation(BindRelationItem),
    Unclassified(UnclassifiedItem),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportItem {
    pub is_preset: bool,
    pub target: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideItem {
    pub target: QualIdent,
    pub exclude_where: Expr,
    pub because: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindItem {
    pub label: Option<String>,
    pub source_type: QualIdent,
    pub filter: Option<Expr>,
    pub targets: Vec<QualIdent>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindRelationItem {
    pub source_relation: QualIdent,
    pub targets: Vec<QualIdent>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnclassifiedPolicy {
    Fail,
    Warn,
    Allow,
}

impl fmt::Display for UnclassifiedPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UnclassifiedPolicy::Fail => f.write_str("fail"),
            UnclassifiedPolicy::Warn => f.write_str("warn"),
            UnclassifiedPolicy::Allow => f.write_str("allow"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnclassifiedItem {
    pub source_type: QualIdent,
    pub policy: UnclassifiedPolicy,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptionsDecl {
    pub name: String,
    pub items: Vec<ExceptItem>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptionComment {
    pub date: String,
    pub author: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptItem {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub metadata: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub comments: Vec<ExceptionComment>,
    pub rule: QualIdent,
    pub source_type: QualIdent,
    pub source_filter: Option<Expr>,
    pub when: Option<Expr>,
    pub because: String,
    pub span: Span,
}

// --- L2 Test Scenario ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExpectedStatus {
    Pass,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScenarioExpect {
    Pass,
    Fail,
    Rules(Vec<(QualIdent, ExpectedStatus)>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioDecl {
    pub name: String,
    pub metamodels: Vec<QualIdent>,
    pub expect: ScenarioExpect,
    /// Current projection. A single-snapshot fixture cannot silently stand
    /// in for a temporal scenario with an empty predecessor.
    pub items: Vec<ScenarioItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporal: Option<ScenarioHistory>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioHistory {
    pub previous: Vec<ScenarioItem>,
    pub pairs: Vec<ScenarioPair>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioPair {
    pub current: String,
    pub previous: String,
    pub modified: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScenarioItem {
    Instance(InstanceDecl),
    RelFact(RelFact),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceDecl {
    pub ty: QualIdent,
    pub name: String,
    pub fields: Vec<(String, Literal, Span)>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelFact {
    pub receiver: String,
    pub relation: String,
    pub args: Vec<String>,
    pub span: Span,
}
