//! The typechecker's output for rule bodies: a *resolved* tree.
//!
//! Name resolution happens exactly once, while a rule is type-checked
//! (`typecheck::expr`). Every name in the tree is already a canonical symbol:
//!
//! * variables are [`VarId`]s (one per binding site), so there is no scoping left to interpret;
//! * entity, subset and relation names are canonical (`Metamodel.Type`, `Metamodel.Recv.rel`);
//! * enum literals are [`CoreLit::Enum`] with the canonical enum name;
//! * predicate calls are already inlined, in the *caller's* scope;
//! * rule parameters are kept symbolic ([`RTerm::Param`]) because their values are only known
//!   when a ruleset instantiates the rule.
//!
//! `lower` turns this tree into the core IR (desugaring, parameter substitution and
//! capture-avoiding naming). It never consults a metamodel and has no fallbacks: a tree that does
//! not lower is a bug in the typechecker, reported as [`crate::LangError::Internal`].

use siv_ir::ast::{AggKind, ArithOp, InvariantKind, QuantKind};
use siv_ir::ir::{CoreCmpOp, CoreLit};

/// Identity of one variable binding site within a resolved rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VarId(pub u32);

/// A binding site: the source name is kept for readable lowered output only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RVar {
    pub id: VarId,
    pub name: String,
}

/// A `for` variable or quantified variable together with its canonical type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RBinding {
    pub var: RVar,
    /// Canonical entity/subset name (`Metamodel.Type`).
    pub ty: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RFormula {
    BoolLit(bool),
    Not(Box<RFormula>),
    And(Vec<RFormula>),
    Or(Vec<RFormula>),
    Implies(Box<RFormula>, Box<RFormula>),
    /// `forall`/`exists` over one or more variables (bound left to right).
    Quant {
        kind: QuantKind,
        vars: Vec<RBinding>,
        body: Box<RFormula>,
    },
    /// Relation call `receiver.rel(args)`; `relation` is the canonical relation name.
    Rel {
        relation: String,
        receiver: VarId,
        args: Vec<VarId>,
    },
    Reaches {
        from: VarId,
        to: VarId,
        via: String,
        avoiding: Option<String>,
    },
    /// `acyclic(rel)` over the entities of canonical type `receiver`.
    Acyclic {
        relation: String,
        receiver: String,
    },
    Temporal {
        var: VarId,
        check: siv_ir::ir::TemporalCheck,
    },
    HasPrevious {
        var: VarId,
        field: String,
    },
    Has {
        var: VarId,
        field: String,
    },
    /// Comparison of two value terms.
    Cmp {
        op: CoreCmpOp,
        left: RTerm,
        right: RTerm,
    },
    /// `==` / `!=` between two Bool-valued formulas (`has(x.f) == true`, `p(x) != q(x)`).
    BoolCmp {
        op: CoreCmpOp,
        left: Box<RFormula>,
        right: Box<RFormula>,
    },
    /// A Bool-valued term used as a formula (`x.flag`, a Bool rule parameter).
    Atom(RTerm),
}

/// Both cases lower to the same literal coefficient in the core IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coefficient {
    Literal(i64),
    Param(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RTerm {
    PreviousAttr {
        var: VarId,
        field: String,
    },
    Attr {
        var: VarId,
        field: String,
    },
    Var(VarId),
    /// A rule parameter, replaced by its value when the rule is lowered.
    Param(String),
    Lit(CoreLit),
    Arith {
        op: ArithOp,
        left: Box<RTerm>,
        right: Box<RTerm>,
    },
    Scale {
        coeff: Coefficient,
        term: Box<RTerm>,
    },
    Count {
        var: RBinding,
        filter: Option<Box<RFormula>>,
    },
    Aggregate {
        kind: AggKind,
        value: Box<RTerm>,
        var: RBinding,
        filter: Option<Box<RFormula>>,
    },
}

/// A type-checked rule with every name resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRule {
    /// Predicate dependencies retained across inlining, including nested calls.
    pub called_predicates: std::collections::BTreeSet<String>,
    /// Dotted rule name.
    pub name: String,
    /// The rule's `on` metamodels, in declaration order.
    pub metamodels: Vec<String>,
    /// The top-level `for` variables.
    pub vars: Vec<RBinding>,
    pub when: Option<RFormula>,
    pub kind: InvariantKind,
    pub body: RFormula,
}
