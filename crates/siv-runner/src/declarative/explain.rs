//! Optional, read-only expansion of an already decided violation. Reuse
//! the evaluator's lowering and materialized graph tables. Never make an
//! explanation part of the decision, count, exception or identity.
use super::{
    CoreFormula as F, CoreTerm as T, DeclarativeEvaluation, MergedRule, Result, SqlCtx, deferred,
};
use rusqlite::{Connection, params_from_iter};
use siv_ir::verdict::{QuantifierEvidence, QuantifierKind, QuantifierMatch};
use std::collections::{BTreeMap, BTreeSet, HashMap};

// Count matches across findings and descendants. A renderer-only limit
// still permits a nested cross product to exhaust the verifier's memory.
const MATCHES_PER_RULE: usize = 16_384;

fn limit_message() -> String {
    format!("witness limit {MATCHES_PER_RULE} reached for this rule")
}

// The subject prefix is already represented by the finding tuple.
// It cannot require a second query to recover quantifier evidence.
pub(crate) fn witness_formula(rule: &MergedRule) -> Option<&F> {
    let mut formula = &rule.formula;
    for _ in &rule.for_vars {
        let F::Forall { body, .. } = formula else {
            return None;
        };
        formula = body;
    }
    quantified(formula).then_some(formula)
}

/// An explanation can be deterministic but partial. Keep the traversal
/// order in that case: changing a waiver can give a different finding
/// first access to a limited witness budget. A failed query stays Missing.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum Witnesses {
    Missing,
    Complete,
    Partial(Vec<usize>),
}

pub(crate) fn witness_order(
    rule: &MergedRule,
    evaluation: &DeclarativeEvaluation,
    exceptions: &crate::tolerances::Exceptions,
    baselines: &crate::baseline::BaselineState,
) -> Vec<usize> {
    // Prioritize blocking findings, without disturbing SQL order or the
    // parallel vector of exception matches used by policy evaluation.
    let recorded = baselines.records(&rule.name);
    let needs_id = recorded.is_some() || exceptions.has_fingerprints(&rule.name);
    if !needs_id && evaluation.matched.iter().all(Vec::is_empty) {
        return (0..evaluation.raw.findings.len()).collect();
    }
    let mut ordered: Vec<_> = evaluation
        .raw
        .findings
        .iter()
        .zip(&evaluation.matched)
        .enumerate()
        .map(|(index, (finding, typed))| {
            let waived = if !typed.is_empty() {
                true
            } else if needs_id {
                let (id, matches) = exceptions.fingerprint_matches(&rule.name, finding);
                matches.is_some()
                    || recorded
                        .as_ref()
                        .is_some_and(|entries| entries.accepts(&id, finding))
            } else {
                false
            };
            (waived, index)
        })
        .collect();
    ordered.sort_by_key(|(waived, _)| *waived);
    ordered.into_iter().map(|(_, index)| index).collect()
}

pub(super) fn append(
    conn: &Connection,
    ctx: &mut SqlCtx<'_>,
    rule: &MergedRule,
    evaluation: &mut DeclarativeEvaluation,
    exceptions: &crate::tolerances::Exceptions,
    baselines: &crate::baseline::BaselineState,
) {
    let Some(formula) = witness_formula(rule) else {
        return;
    };
    if !ctx.deferred {
        if let Err(e) = deferred::register(conn) {
            for f in &mut evaluation.raw.findings {
                f.evidence.incomplete = Some(e.to_string());
            }
            return;
        }
        ctx.deferred = true;
    }
    let ordered = witness_order(rule, evaluation, exceptions, baselines);
    let mut failed = false;
    let mut remaining = MATCHES_PER_RULE;
    for &index in &ordered {
        let finding = &mut evaluation.raw.findings[index];
        if remaining == 0 {
            finding.evidence.incomplete = Some(limit_message());
            continue;
        }
        let mut scope = Scope::default();
        for ((var, ty), id) in rule.for_vars.iter().zip(&finding.tuple) {
            scope.bind(var, ty, id);
        }
        let mut trace = Trace {
            conn,
            ctx,
            remaining: &mut remaining,
            incomplete: None,
        };
        if let Err(e) = trace.visit(formula, false, &scope, &mut finding.evidence.quantifiers) {
            failed = true;
            trace.incomplete = Some(e.to_string());
        }
        finding.evidence.incomplete = trace.incomplete;
    }
    if !failed {
        evaluation.witnesses = if evaluation
            .raw
            .findings
            .iter()
            .all(|f| f.evidence.incomplete.is_none())
        {
            Witnesses::Complete
        } else {
            Witnesses::Partial(ordered)
        };
    }
}

#[derive(Clone, Default)]
struct Scope {
    columns: HashMap<String, String>,
    types: HashMap<String, String>,
    ids: Vec<String>,
}

impl Scope {
    fn bind(&mut self, name: &str, ty: &str, id: &str) {
        self.ids.push(id.into());
        self.columns
            .insert(name.into(), format!("?{}", self.ids.len()));
        self.types.insert(name.into(), ty.into());
    }
}

fn quantified(f: &F) -> bool {
    match f {
        F::Exists { .. } | F::Forall { .. } => true,
        F::Not(child) => quantified(child),
        F::Implies(a, b) => quantified(a) || quantified(b),
        F::And(parts) | F::Or(parts) => parts.iter().any(quantified),
        _ => false,
    }
}

struct Trace<'a, 'm> {
    conn: &'a Connection,
    ctx: &'a mut SqlCtx<'m>,
    remaining: &'a mut usize,
    incomplete: Option<String>,
}

impl Trace<'_, '_> {
    fn overflow(&mut self) {
        self.incomplete = Some("integer overflow while enumerating quantifier evidence".into());
    }

    /// An OR can succeed via either branch, and an AND can fail via either
    /// branch. Attribute witnesses only to branches supporting the result.
    fn alternative(
        &mut self,
        f: &F,
        truth: bool,
        scope: &Scope,
        out: &mut Vec<QuantifierEvidence>,
    ) -> Result<()> {
        if !quantified(f) {
            return Ok(());
        }
        if *self.remaining == 0 {
            self.incomplete = Some(limit_message());
            return Ok(());
        }
        let sql = self.ctx.lower_formula(f, &scope.columns, &scope.types)?;
        let mut stmt = self.conn.prepare(&format!("SELECT ({sql})"))?;
        let args = params_from_iter(scope.ids.iter().take(stmt.parameter_count()));
        match stmt.query_row(args, |row| row.get::<_, Option<bool>>(0))? {
            Some(value) if value == truth => self.visit(f, truth, scope, out)?,
            None => self.overflow(),
            _ => {}
        }
        Ok(())
    }

    fn visit(
        &mut self,
        f: &F,
        truth: bool,
        scope: &Scope,
        out: &mut Vec<QuantifierEvidence>,
    ) -> Result<()> {
        match f {
            F::Not(inner) => self.visit(inner, !truth, scope, out)?,
            F::Implies(a, b) if truth => {
                self.alternative(a, false, scope, out)?;
                self.alternative(b, true, scope, out)?;
            }
            F::Implies(a, b) => {
                self.visit(a, true, scope, out)?;
                self.visit(b, false, scope, out)?;
            }
            F::And(parts) | F::Or(parts) => {
                for part in parts {
                    if matches!(f, F::And(_)) == truth {
                        self.visit(part, truth, scope, out)?;
                    } else {
                        self.alternative(part, truth, scope, out)?;
                    }
                }
            }
            F::Exists { var, ty, body } | F::Forall { var, ty, body } => {
                let exists = matches!(f, F::Exists { .. });
                // acyclic has no user-written variable. Keep its generated
                // binding for SQL, and name the relation in the report.
                let variable = if var.starts_with("__acyclic_x__")
                    && let Some((relation, _)) = super::acyclic_relation(f)
                {
                    format!("acyclic({relation})")
                } else {
                    var.clone()
                };
                let evidence = QuantifierEvidence {
                    variable,
                    entity_type: ty.clone(),
                    quantifier: if exists {
                        QuantifierKind::Exists
                    } else {
                        QuantifierKind::Forall
                    },
                    matches: Vec::new(),
                };
                out.push(evidence);
                // No satisfying binding for a false existential. Dually,
                // a true universal has no counterexamples.
                if exists == truth {
                    self.enumerate(var, body, scope, out.last_mut().unwrap())?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn enumerate(
        &mut self,
        name: &str,
        body: &F,
        scope: &Scope,
        result: &mut QuantifierEvidence,
    ) -> Result<()> {
        if *self.remaining == 0 {
            self.incomplete = Some(limit_message());
            return Ok(());
        }
        let ty = &result.entity_type;
        let (domain, columns, types) = self.ctx.domains_of(&[(name.to_owned(), ty.clone())]);
        let mut local = scope.clone();
        local.columns.extend(columns);
        local.types.extend(types);
        let test = self.ctx.lower_formula(body, &local.columns, &local.types)?;
        // Keep UNKNOWN rows visible so one overflow cannot erase the
        // witnesses that did evaluate. The candidate ID is a bound parameter
        // in descendant queries, including IDs containing quotes or NULs.
        let sql = domain.select(&format!("{}, ({test})", domain.ids[0]), None);
        let mut stmt = self.conn.prepare(&format!("{sql} ORDER BY 1"))?;
        let args = params_from_iter(scope.ids.iter().take(stmt.parameter_count()));
        let mut rows = stmt.query(args)?;
        let truth = result.quantifier == QuantifierKind::Exists;
        let nested = quantified(body);
        let mut fields = BTreeSet::new();
        compared_fields(body, name, &mut fields);
        while let Some(row) = rows.next()? {
            let Some(value) = row.get::<_, Option<bool>>(1)? else {
                self.overflow();
                continue;
            };
            if value != truth {
                continue;
            }
            if *self.remaining == 0 {
                self.incomplete = Some(limit_message());
                break;
            }
            // Reserve the parent before expanding its descendants.
            *self.remaining -= 1;
            let id: String = row.get(0)?;
            let mut witness = QuantifierMatch {
                values: self.values(&id, super::previous_base(ty).is_some(), &fields)?,
                entity_id: id,
                nested: Vec::new(),
            };
            if nested {
                let mut inner = scope.clone();
                inner.bind(name, ty, &witness.entity_id);
                self.visit(body, truth, &inner, &mut witness.nested)?;
            }
            result.matches.push(witness);
        }
        Ok(())
    }

    fn values(
        &self,
        id: &str,
        previous_domain: bool,
        fields: &BTreeSet<(bool, &str)>,
    ) -> Result<BTreeMap<String, serde_json::Value>> {
        let mut values = BTreeMap::new();
        // IDs are scoped to a snapshot. A reused ID on the other side need
        // not identify the same entity. Use only the declared correspondence.
        for previous in [false, true] {
            if !fields.iter().any(|(side, _)| *side == previous) {
                continue;
            }
            let table = if previous {
                "mm_previous_attrs"
            } else {
                "mm_attrs"
            };
            let key = match (previous_domain, previous) {
                (true, false) => "(SELECT current_id FROM mm_temporal_pairs WHERE previous_id=?1)",
                (false, true) => "(SELECT previous_id FROM mm_temporal_pairs WHERE current_id=?1)",
                _ => "?1",
            };
            let mut stmt = self.conn.prepare_cached(&format!(
                "SELECT attr_name, val_text, val_int, val_bool FROM {table} WHERE entity_id = {key}"
            ))?;
            let mut rows = stmt.query([id])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(0)?;
                if fields.contains(&(previous, name.as_str())) {
                    let value = if let Some(b) = row.get::<_, Option<bool>>(3)? {
                        b.into()
                    } else if let Some(i) = row.get::<_, Option<i64>>(2)? {
                        i.into()
                    } else {
                        serde_json::Value::from(row.get::<_, Option<String>>(1)?)
                    };
                    values.insert(
                        if previous {
                            format!("previous.{name}")
                        } else {
                            name
                        },
                        value,
                    );
                }
            }
        }
        Ok(values)
    }
}

// Do not disclose unrelated attributes, including those read only by
// has(), or by another entity of the same type.
fn compared_fields<'a>(f: &'a F, name: &str, fields: &mut BTreeSet<(bool, &'a str)>) {
    fn term<'a>(t: &'a T, name: &str, fields: &mut BTreeSet<(bool, &'a str)>) {
        match t {
            T::Attr { var, field } if var == name => {
                fields.insert((false, field));
            }
            T::PreviousAttr { var, field } if var == name => {
                fields.insert((true, field));
            }
            T::Arith { left, right, .. } => {
                term(left, name, fields);
                term(right, name, fields);
            }
            T::Scale { term: arg, .. } => term(arg, name, fields),
            T::Count { var, filter, .. } | T::Aggregate { var, filter, .. } if var != name => {
                if let T::Aggregate { value, .. } = t {
                    term(value, name, fields);
                }
                if let Some(filter) = filter {
                    compared_fields(filter, name, fields);
                }
            }
            _ => {}
        }
    }
    match f {
        F::Cmp { left, right, .. } => {
            term(left, name, fields);
            term(right, name, fields);
        }
        F::And(parts) | F::Or(parts) => {
            for part in parts {
                compared_fields(part, name, fields);
            }
        }
        F::Implies(a, b) => {
            compared_fields(a, name, fields);
            compared_fields(b, name, fields);
        }
        F::Not(inner) => compared_fields(inner, name, fields),
        F::Exists { var, body, .. } | F::Forall { var, body, .. } if var != name => {
            compared_fields(body, name, fields)
        }
        _ => {}
    }
}
