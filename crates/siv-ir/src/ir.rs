use crate::Span;
use crate::ast::{AggKind, ArithOp, Expr, UnclassifiedPolicy};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Comparison operators valid in desugared `CoreFormula` (`in` is desugared to `Or(Eq, ...)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CoreCmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    StartsWith,
    EndsWith,
    Contains,
}

impl CoreCmpOp {
    pub fn text_predicate(name: &str) -> Option<Self> {
        match name {
            "starts_with" => Some(Self::StartsWith),
            "ends_with" => Some(Self::EndsWith),
            "contains" => Some(Self::Contains),
            _ => None,
        }
    }

    pub fn is_text(self) -> bool {
        matches!(self, Self::StartsWith | Self::EndsWith | Self::Contains)
    }

    /// Runtime semantics for validated literal text predicates.
    pub fn matches_text(self, text: &str, pattern: &str) -> bool {
        match self {
            Self::StartsWith => text.starts_with(pattern),
            Self::EndsWith => text.ends_with(pattern),
            Self::Contains => text.contains(pattern),
            _ => unreachable!("non-text comparison"),
        }
    }
}

impl fmt::Display for CoreCmpOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreCmpOp::Eq => f.write_str("=="),
            CoreCmpOp::Ne => f.write_str("!="),
            CoreCmpOp::Lt => f.write_str("<"),
            CoreCmpOp::Le => f.write_str("<="),
            CoreCmpOp::Gt => f.write_str(">"),
            CoreCmpOp::Ge => f.write_str(">="),
            CoreCmpOp::StartsWith => f.write_str("starts_with"),
            CoreCmpOp::EndsWith => f.write_str("ends_with"),
            CoreCmpOp::Contains => f.write_str("contains"),
        }
    }
}

/// Domain labels stay disjoint even when a user names a metamodel "previous".
/// ':' cannot occur inside an identifier accepted by the source grammar.
pub fn previous_type(ty: &str) -> String {
    format!("previous:{ty}")
}
pub fn previous_base(ty: &str) -> Option<&str> {
    ty.strip_prefix("previous:")
}

/// Facts supplied by a temporal extractor, independent of the entity's ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TemporalCheck {
    HasCurrent,
    HasPrevious,
    Modified,
}

/// Desugared, predicate-inlined core formula consumed by `siv-solver` and `siv-runner`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoreFormula {
    BoolLit(bool),
    Not(Box<CoreFormula>),
    And(Vec<CoreFormula>),
    Or(Vec<CoreFormula>),
    Implies(Box<CoreFormula>, Box<CoreFormula>),
    Forall {
        var: String,
        ty: String,
        body: Box<CoreFormula>,
    },
    Exists {
        var: String,
        ty: String,
        body: Box<CoreFormula>,
    },
    Rel {
        name: String,
        receiver: String,
        args: Vec<String>,
    },
    Reaches {
        from: String,
        to: String,
        via: String,
        avoiding: Option<String>,
    },
    Temporal {
        var: String,
        check: TemporalCheck,
    },
    HasPrevious {
        var: String,
        field: String,
    },
    Has {
        var: String,
        field: String,
    },
    Cmp {
        op: CoreCmpOp,
        left: CoreTerm,
        right: CoreTerm,
    },
}

/// A literal of the core IR: canonical and independent of how (or where) it was written.
///
/// An enum variant is stored with the canonical name of its enum (`Metamodel.Enum`) and the
/// variant name, so `Lifecycle.Expired` and `Storage.Lifecycle.Expired` are the same value and no
/// consumer needs to know which metamodels were active when the rule was written. There is no
/// source span: equality, hashing and serialization depend on the value only.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CoreLit {
    String(String),
    Int(i64),
    Bool(bool),
    Enum {
        enum_canonical: String,
        variant: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoreTerm {
    PreviousAttr {
        var: String,
        field: String,
    },
    Attr {
        var: String,
        field: String,
    },
    Var(String),
    Literal(CoreLit),
    Arith {
        op: ArithOp,
        left: Box<CoreTerm>,
        right: Box<CoreTerm>,
    },
    Scale {
        coeff: i64,
        term: Box<CoreTerm>,
    },
    Count {
        var: String,
        ty: String,
        filter: Option<Box<CoreFormula>>,
    },
    Aggregate {
        kind: AggKind,
        value: Box<CoreTerm>,
        var: String,
        ty: String,
        filter: Option<Box<CoreFormula>>,
    },
}

/// Flattened, conflict-checked project Binder produced by `siv-pkg` (ADR-008 Step 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedBinder {
    pub name: String,
    pub bindings: Vec<ResolvedBinding>,
    pub relation_bindings: Vec<ResolvedRelationBinding>,
    pub unclassified_policies: Vec<ResolvedUnclassified>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedBinding {
    /// Qualified identifier when named (e.g., `postgres_multi_tenant.default_tables`).
    pub qualified_name: Option<String>,
    pub source_type: String,
    pub filter: Option<Expr>,
    pub targets: Vec<String>,
    pub exclusions: Vec<AppliedExclusion>,
    pub defined_in: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedExclusion {
    pub exclude_where: Expr,
    pub because: String,
    pub defined_in: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedRelationBinding {
    pub source_relation: String,
    pub targets: Vec<String>,
    pub defined_in: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedUnclassified {
    pub source_type: String,
    pub policy: UnclassifiedPolicy,
    pub defined_in: Span,
}
