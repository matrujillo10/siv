//! Lowering: the type checker's resolved rules (see [`crate::resolved`]) to the core IR.
//!
//! Lowering is a pure translation. It substitutes rule parameters, desugars (`forbid`, `when`,
//! `in`, `acyclic`, multi-variable quantifiers, Bool equality), and gives every variable a final
//! name, alpha-renaming a binder whenever its name clashes with a variable live in an enclosing
//! scope. It never looks a name up in a metamodel: every type, relation and enum literal in its
//! input is already canonical. An input that does not lower is a typechecker bug and is reported as
//! [`LangError::Internal`]; there are no silent fallbacks.

use crate::error::{LangError, Result};
use crate::resolved::{Coefficient, RBinding, RFormula, RTerm, RVar, ResolvedRule, VarId};
use crate::typecheck::{TypeEnv, resolve_exception_guard};
use siv_ir::ast::*;
use siv_ir::ir::{CoreCmpOp, CoreFormula, CoreLit, CoreTerm};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A lowered rule, kept in parts so that consumers (the model merger) never re-derive any of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredRule {
    /// Dotted rule name.
    pub name: String,
    /// The rule's `on` metamodels.
    pub metamodels: Vec<String>,
    /// The top-level `for` variables `(name, canonical type)`, outermost first.
    pub vars: Vec<(String, String)>,
    /// The `when` guard, if any.
    pub guard: Option<CoreFormula>,
    pub kind: InvariantKind,
    /// The invariant body before negation. Prohibitions supply an implicit `true`.
    pub body: CoreFormula,
    /// The parameter values the rule was lowered with (defaults and overrides).
    pub params: BTreeMap<String, Literal>,
}

impl LoweredRule {
    /// The rule as one closed formula: `forall vars. guard -> (body | not body)`.
    pub fn formula(&self) -> CoreFormula {
        let mut body = self.body.clone();
        if matches!(
            self.kind,
            InvariantKind::Forbid | InvariantKind::Prohibition
        ) {
            body = CoreFormula::Not(Box::new(body));
        }
        let mut formula = match &self.guard {
            Some(g) => CoreFormula::Implies(Box::new(g.clone()), Box::new(body)),
            None => body,
        };
        for (name, ty) in self.vars.iter().rev() {
            formula = CoreFormula::Forall {
                var: name.clone(),
                ty: ty.clone(),
                body: Box::new(formula),
            };
        }
        formula
    }
}

/// Lowers a type-checked rule, instantiated with `param_overrides` (ruleset arguments) over its
/// declared defaults.
///
/// `env` must be the `TypeEnv` returned by type-checking the files that contain `rule`; the rule's
/// resolution is looked up there by name.
pub fn lower_rule(
    env: &TypeEnv,
    rule: &RuleDecl,
    param_overrides: &HashMap<String, Literal>,
) -> Result<LoweredRule> {
    let name = rule.name.as_dotted();
    let resolved = env
        .resolved_rules
        .get(&name)
        .ok_or_else(|| LangError::Internal {
            message: format!("rule '{name}' has no resolution in the type environment"),
        })?;
    let params = resolve_params(rule, param_overrides)?;
    lower_resolved(resolved, &params)
}

fn lower_resolved(rule: &ResolvedRule, params: &HashMap<String, Literal>) -> Result<LoweredRule> {
    let lowerer = Lowerer {
        params,
        fresh: Cell::new(0),
    };
    let mut names = Names::default();
    let mut vars = Vec::with_capacity(rule.vars.len());
    for b in &rule.vars {
        // `for` variables keep their source names (they are the outermost binders).
        names.names.insert(b.var.id, b.var.name.clone());
        names.live.insert(b.var.name.clone());
        vars.push((b.var.name.clone(), b.ty.clone()));
    }
    // The body is lowered before the guard so fresh variable numbering is stable.
    let body = lowerer.formula(&names, &rule.body)?;
    let guard = match &rule.when {
        Some(w) => Some(lowerer.formula(&names, w)?),
        None => None,
    };
    Ok(LoweredRule {
        name: rule.name.clone(),
        metamodels: rule.metamodels.clone(),
        vars,
        guard,
        kind: rule.kind,
        body,
        params: params.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
    })
}

/// Lowers the `when` guard of an exception.
///
/// `target_var` is the rule's `for` variable the exception binds to and `target_canons` the
/// canonical types of the binding's targets. The guard is resolved by the type checker's resolver
/// (bare names are fields of `target_var`); the result mentions `target_var` by that name.
pub fn lower_exception_guard(
    env: &TypeEnv,
    target_var: &str,
    target_canons: &[String],
    when: &Expr,
) -> Result<CoreFormula> {
    let guard = resolve_exception_guard(env, target_var, target_canons, when)?;
    let lowerer = Lowerer {
        params: &HashMap::new(),
        fresh: Cell::new(0),
    };
    let mut names = Names::default();
    names.names.insert(guard.var.id, target_var.to_string());
    names.live.insert(target_var.to_string());
    lowerer.formula(&names, &guard.formula)
}

/// The value of every parameter of `rule`: the ruleset override, else the declared default.
/// Rejects unknown override keys and any literal whose primitive type does not match the
/// parameter's declared `PrimType`.
pub fn resolve_params(
    rule: &RuleDecl,
    param_overrides: &HashMap<String, Literal>,
) -> Result<HashMap<String, Literal>> {
    let rname = rule.name.as_dotted();
    for key in param_overrides.keys() {
        if !rule.params.iter().any(|p| &p.name == key) {
            return Err(LangError::Type {
                span: rule.span.clone(),
                message: format!("rule '{rname}' has no parameter '{key}'"),
            });
        }
    }
    let mut params: HashMap<String, Literal> = HashMap::new();
    for p in &rule.params {
        let lit = if let Some(v) = param_overrides.get(&p.name) {
            v
        } else if let Some(def) = &p.default {
            def
        } else {
            return Err(LangError::Type {
                span: p.span.clone(),
                message: format!(
                    "missing value for required parameter '{}' of rule '{rname}'",
                    p.name
                ),
            });
        };
        let matches = matches!(
            (p.ty, lit),
            (PrimType::String, Literal::String(_))
                | (PrimType::Int, Literal::Int(_))
                | (PrimType::Bool, Literal::Bool(_))
        );
        if !matches {
            return Err(LangError::Type {
                span: p.span.clone(),
                message: format!(
                    "parameter '{}' of rule '{rname}' expects {}, got {}",
                    p.name,
                    p.ty,
                    literal_kind_name(lit)
                ),
            });
        }
        params.insert(p.name.clone(), lit.clone());
    }
    Ok(params)
}

fn literal_kind_name(lit: &Literal) -> &'static str {
    match lit {
        Literal::String(_) => "String",
        Literal::Int(_) => "Int",
        Literal::Bool(_) => "Bool",
        Literal::EnumRef(_) => "Enum",
    }
}

/// Final names of the variables in scope.
#[derive(Clone, Default)]
struct Names {
    names: HashMap<VarId, String>,
    /// Every lowered name currently live in an enclosing scope (for capture-avoiding renaming).
    live: HashSet<String>,
}

impl Names {
    fn get(&self, id: VarId) -> Result<String> {
        self.names
            .get(&id)
            .cloned()
            .ok_or_else(|| LangError::Internal {
                message: format!("variable #{} is not bound at its use", id.0),
            })
    }
}

struct Lowerer<'a> {
    params: &'a HashMap<String, Literal>,
    fresh: Cell<usize>,
}

impl Lowerer<'_> {
    fn alloc_fresh(&self, base: &str) -> String {
        let n = self.fresh.get() + 1;
        self.fresh.set(n);
        format!("{base}__{n}")
    }

    /// Introduces a newly bound variable, alpha-renaming it whenever its name collides with an
    /// enclosing live variable.
    fn bind(&self, names: &Names, var: &RVar) -> (String, Names) {
        let mut inner = names.clone();
        let lowered = if inner.live.contains(&var.name) {
            let mut candidate = self.alloc_fresh(&var.name);
            while inner.live.contains(&candidate) {
                candidate = self.alloc_fresh(&var.name);
            }
            candidate
        } else {
            var.name.clone()
        };
        inner.names.insert(var.id, lowered.clone());
        inner.live.insert(lowered.clone());
        (lowered, inner)
    }

    fn param(&self, name: &str) -> Result<&Literal> {
        self.params.get(name).ok_or_else(|| LangError::Internal {
            message: format!("rule parameter '{name}' has no value"),
        })
    }

    fn formula(&self, names: &Names, f: &RFormula) -> Result<CoreFormula> {
        Ok(match f {
            RFormula::BoolLit(b) => CoreFormula::BoolLit(*b),
            RFormula::Not(inner) => CoreFormula::Not(Box::new(self.formula(names, inner)?)),
            RFormula::And(parts) => CoreFormula::And(
                parts
                    .iter()
                    .map(|p| self.formula(names, p))
                    .collect::<Result<_>>()?,
            ),
            RFormula::Or(parts) => CoreFormula::Or(
                parts
                    .iter()
                    .map(|p| self.formula(names, p))
                    .collect::<Result<_>>()?,
            ),
            RFormula::Implies(a, b) => CoreFormula::Implies(
                Box::new(self.formula(names, a)?),
                Box::new(self.formula(names, b)?),
            ),
            RFormula::Quant { kind, vars, body } => {
                let mut cur = names.clone();
                let mut lowered_vars = Vec::with_capacity(vars.len());
                for RBinding { var, ty } in vars {
                    let (lowered, next) = self.bind(&cur, var);
                    cur = next;
                    lowered_vars.push((lowered, ty.clone()));
                }
                let mut inner = self.formula(&cur, body)?;
                for (var, ty) in lowered_vars.into_iter().rev() {
                    inner = match kind {
                        QuantKind::Forall => CoreFormula::Forall {
                            var,
                            ty,
                            body: Box::new(inner),
                        },
                        QuantKind::Exists => CoreFormula::Exists {
                            var,
                            ty,
                            body: Box::new(inner),
                        },
                    };
                }
                inner
            }
            RFormula::Rel {
                relation,
                receiver,
                args,
            } => CoreFormula::Rel {
                name: relation.clone(),
                receiver: names.get(*receiver)?,
                args: args.iter().map(|a| names.get(*a)).collect::<Result<_>>()?,
            },
            RFormula::Reaches {
                from,
                to,
                via,
                avoiding,
            } => CoreFormula::Reaches {
                from: names.get(*from)?,
                to: names.get(*to)?,
                via: via.clone(),
                avoiding: avoiding.clone(),
            },
            RFormula::Acyclic { relation, receiver } => {
                let var = self.alloc_fresh("__acyclic_x");
                CoreFormula::Forall {
                    var: var.clone(),
                    ty: receiver.clone(),
                    body: Box::new(CoreFormula::Not(Box::new(CoreFormula::Reaches {
                        from: var.clone(),
                        to: var,
                        via: relation.clone(),
                        avoiding: None,
                    }))),
                }
            }
            RFormula::Temporal { var, check } => CoreFormula::Temporal {
                var: names.get(*var)?,
                check: *check,
            },
            RFormula::HasPrevious { var, field } => CoreFormula::HasPrevious {
                var: names.get(*var)?,
                field: field.clone(),
            },
            RFormula::Has { var, field } => CoreFormula::Has {
                var: names.get(*var)?,
                field: field.clone(),
            },
            RFormula::Cmp { op, left, right } => CoreFormula::Cmp {
                op: *op,
                left: self.term(names, left)?,
                right: self.term(names, right)?,
            },
            RFormula::BoolCmp { op, left, right } => {
                let fa = self.formula(names, left)?;
                let fb = self.formula(names, right)?;
                lower_bool_formula_cmp(*op, fa, fb)?
            }
            RFormula::Atom(term) => match term {
                RTerm::Param(name) => match self.param(name)? {
                    Literal::Bool(b) => CoreFormula::BoolLit(*b),
                    other => {
                        return Err(LangError::Internal {
                            message: format!(
                                "Bool parameter '{name}' has a non-Bool value {other}"
                            ),
                        });
                    }
                },
                other => CoreFormula::Cmp {
                    op: CoreCmpOp::Eq,
                    left: self.term(names, other)?,
                    right: CoreTerm::Literal(CoreLit::Bool(true)),
                },
            },
        })
    }

    fn term(&self, names: &Names, t: &RTerm) -> Result<CoreTerm> {
        Ok(match t {
            RTerm::PreviousAttr { var, field } => CoreTerm::PreviousAttr {
                var: names.get(*var)?,
                field: field.clone(),
            },
            RTerm::Attr { var, field } => CoreTerm::Attr {
                var: names.get(*var)?,
                field: field.clone(),
            },
            RTerm::Var(id) => CoreTerm::Var(names.get(*id)?),
            RTerm::Param(name) => CoreTerm::Literal(match self.param(name)? {
                Literal::String(s) => CoreLit::String(s.clone()),
                Literal::Int(n) => CoreLit::Int(*n),
                Literal::Bool(b) => CoreLit::Bool(*b),
                Literal::EnumRef(qi) => {
                    return Err(LangError::Internal {
                        message: format!(
                            "parameter '{name}' has the enum value '{qi}', but parameters are String, Int or Bool"
                        ),
                    });
                }
            }),
            RTerm::Lit(lit) => CoreTerm::Literal(lit.clone()),
            RTerm::Arith { op, left, right } => CoreTerm::Arith {
                op: *op,
                left: Box::new(self.term(names, left)?),
                right: Box::new(self.term(names, right)?),
            },
            RTerm::Scale { coeff, term } => CoreTerm::Scale {
                coeff: match coeff {
                    Coefficient::Literal(value) => *value,
                    Coefficient::Param(name) => match self.param(name)? {
                        Literal::Int(value) => *value,
                        other => {
                            return Err(LangError::Internal {
                                message: format!(
                                    "Int coefficient '{name}' has a non-Int value {other}"
                                ),
                            });
                        }
                    },
                },
                term: Box::new(self.term(names, term)?),
            },
            RTerm::Count { var, filter } => {
                let (lowered, nested) = self.bind(names, &var.var);
                let filter = match filter {
                    Some(f) => Some(Box::new(self.formula(&nested, f)?)),
                    None => None,
                };
                CoreTerm::Count {
                    var: lowered,
                    ty: var.ty.clone(),
                    filter,
                }
            }
            RTerm::Aggregate {
                kind,
                value,
                var,
                filter,
            } => {
                let (lowered, nested) = self.bind(names, &var.var);
                let filter = match filter {
                    Some(f) => Some(Box::new(self.formula(&nested, f)?)),
                    None => None,
                };
                CoreTerm::Aggregate {
                    kind: *kind,
                    value: Box::new(self.term(&nested, value)?),
                    var: lowered,
                    ty: var.ty.clone(),
                    filter,
                }
            }
        })
    }
}

/// `a == b` / `a != b` between two Bool formulas.
fn lower_bool_formula_cmp(op: CoreCmpOp, fa: CoreFormula, fb: CoreFormula) -> Result<CoreFormula> {
    Ok(match (op, fa, fb) {
        (CoreCmpOp::Eq, f, CoreFormula::BoolLit(true))
        | (CoreCmpOp::Eq, CoreFormula::BoolLit(true), f)
        | (CoreCmpOp::Ne, f, CoreFormula::BoolLit(false))
        | (CoreCmpOp::Ne, CoreFormula::BoolLit(false), f) => f,
        (CoreCmpOp::Eq, f, CoreFormula::BoolLit(false))
        | (CoreCmpOp::Eq, CoreFormula::BoolLit(false), f)
        | (CoreCmpOp::Ne, f, CoreFormula::BoolLit(true))
        | (CoreCmpOp::Ne, CoreFormula::BoolLit(true), f) => CoreFormula::Not(Box::new(f)),
        (CoreCmpOp::Eq, a, b) => CoreFormula::Or(vec![
            CoreFormula::And(vec![a.clone(), b.clone()]),
            CoreFormula::And(vec![
                CoreFormula::Not(Box::new(a)),
                CoreFormula::Not(Box::new(b)),
            ]),
        ]),
        (CoreCmpOp::Ne, a, b) => CoreFormula::Or(vec![
            CoreFormula::And(vec![a.clone(), CoreFormula::Not(Box::new(b.clone()))]),
            CoreFormula::And(vec![CoreFormula::Not(Box::new(a)), b]),
        ]),
        (other, _, _) => {
            return Err(LangError::Internal {
                message: format!("'{other}' is not an equality between Bool formulas"),
            });
        }
    })
}
