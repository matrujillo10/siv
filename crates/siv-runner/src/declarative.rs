use crate::error::{Result, RunnerError};
use rusqlite::Connection;
use siv_ir::ast::{AggKind, ArithOp, PrimType};
use siv_ir::ir::{CoreCmpOp, CoreFormula, CoreLit, CoreTerm};
use siv_ir::verdict::{
    BackendVerdict, ErrorDetail, ErrorKind, Finding, L2Tier, Regime, VerdictStatus,
};
use siv_lang::typecheck::Ty;
use siv_solver::merger::{AppliedException, MergedModel, MergedRule};
use std::collections::{BTreeMap, HashMap};

mod graph;

/// `Finding::entity_id` of a violation of a rule without top-level `for` variables (a global
/// rule such as `acyclic`): its tuple is empty and the rule instance alone identifies it.
pub const GLOBAL_ENTITY_ID: &str = "__system__";

/// Marker every integer-overflow failure carries (our checked functions and SQLite's own `SUM`).
const OVERFLOW_MARKER: &str = "integer overflow";

/// Error raised by the checked arithmetic functions below; the message always contains
/// [`OVERFLOW_MARKER`] so [`overflow_detail`] recognises it after SQLite wraps it.
#[derive(Debug)]
struct IntOverflow(String);

impl std::fmt::Display for IntOverflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{OVERFLOW_MARKER}: {}", self.0)
    }
}

impl std::error::Error for IntOverflow {}

/// Reads one `siv_*` operand: `None` for SQL `NULL` (an absent optional attribute), the value for
/// an integer, and a hard error for anything else (the projector only ever stores `i64`s in
/// `val_int`, so a REAL/TEXT operand means an upstream bug; fail closed rather than coerce).
fn checked_operand(
    ctx: &rusqlite::functions::Context<'_>,
    idx: usize,
) -> rusqlite::Result<Option<i64>> {
    use rusqlite::types::ValueRef;
    match ctx.get_raw(idx) {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(n) => Ok(Some(n)),
        other => Err(rusqlite::Error::UserFunctionError(
            format!(
                "non-integer operand ({:?}) in checked integer arithmetic",
                other.data_type()
            )
            .into(),
        )),
    }
}

fn register_checked_binary(
    conn: &Connection,
    name: &'static str,
    sym: &'static str,
    op: fn(i64, i64) -> Option<i64>,
) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        name,
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        move |ctx| {
            let (Some(a), Some(b)) = (checked_operand(ctx, 0)?, checked_operand(ctx, 1)?) else {
                return Ok(None); // NULL (absent optional attribute) propagates
            };
            op(a, b).map(Some).ok_or_else(|| {
                rusqlite::Error::UserFunctionError(
                    IntOverflow(format!("`{a} {sym} {b}` does not fit in i64")).into(),
                )
            })
        },
    )
}

/// `siv_sum(x)`: the exact sum of the non-`NULL` integers of a group, as an `i64`. Accumulates in
/// `i128` (a group of fewer than 2^64 rows cannot overflow it) and fails only if the *total* does
/// not fit `i64`, so the outcome never depends on row order (SQLite's own `SUM` raises on an
/// overflowing partial sum even when the total fits). `NULL` when the group has no integers,
/// exactly like `SUM`.
struct CheckedSum;

impl rusqlite::functions::Aggregate<Option<i128>, Option<i64>> for CheckedSum {
    fn init(&self, _: &mut rusqlite::functions::Context<'_>) -> rusqlite::Result<Option<i128>> {
        Ok(None)
    }

    fn step(
        &self,
        ctx: &mut rusqlite::functions::Context<'_>,
        acc: &mut Option<i128>,
    ) -> rusqlite::Result<()> {
        if let Some(n) = checked_operand(ctx, 0)? {
            *acc = Some(acc.unwrap_or(0) + i128::from(n));
        }
        Ok(())
    }

    fn finalize(
        &self,
        _: &mut rusqlite::functions::Context<'_>,
        acc: Option<Option<i128>>,
    ) -> rusqlite::Result<Option<i64>> {
        match acc.flatten() {
            None => Ok(None),
            Some(total) => i64::try_from(total).map(Some).map_err(|_| {
                rusqlite::Error::UserFunctionError(
                    IntOverflow(format!("`sum` = {total} does not fit in i64")).into(),
                )
            }),
        }
    }
}

/// Registers `siv_add` / `siv_sub` / `siv_mul` / `siv_sum` on `conn`: exact `i64` arithmetic that
/// aborts the statement with an "integer overflow" error instead of letting SQLite silently
/// promote an overflowing result to REAL (or, for `SUM`, depend on row order). The declarative SQL
/// uses them for every `+`, `-`, scalar `*` and `sum`. Re-registering is harmless (SQLite replaces
/// the function), so it is done on every evaluation.
pub fn register_checked_arithmetic(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    register_checked_binary(conn, "siv_add", "+", i64::checked_add)?;
    register_checked_binary(conn, "siv_sub", "-", i64::checked_sub)?;
    register_checked_binary(conn, "siv_mul", "*", i64::checked_mul)?;
    conn.create_aggregate_function(
        "siv_sum",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        CheckedSum,
    )?;
    Ok(())
}

/// `Some(detail)` when `e` is an integer-overflow failure (ours, or SQLite's own, which reports the
/// bare message `integer overflow`).
fn overflow_detail(e: &rusqlite::Error) -> Option<String> {
    let rusqlite::Error::SqliteFailure(_, Some(msg)) = e else {
        return None;
    };
    if !msg.contains(OVERFLOW_MARKER) {
        return None;
    }
    Some(if msg == OVERFLOW_MARKER {
        "SQLite integer arithmetic exceeded the i64 range".to_string()
    } else {
        msg.clone()
    })
}

/// The `ERROR` verdict for a rule whose evaluation needed an out-of-range intermediate result.
/// `siv` evaluates arithmetic exactly over `i64`; when that is impossible the verdict is unknown,
/// and an unknown verdict is `ERROR`, never `PASS`/`FAIL`.
fn overflow_verdict(rule: &MergedRule, detail: &str) -> BackendVerdict {
    let backend_id = format!("declarative:{}", rule.name);
    BackendVerdict {
        backend_id: backend_id.clone(),
        rule: rule.name.clone(),
        regime: Regime::ExactStatic,
        l2_tier: L2Tier::DeclarativeExact,
        status: VerdictStatus::Error,
        blocking_no_evidence: false,
        findings: Vec::new(),
        error: Some(ErrorDetail {
            kind: ErrorKind::IntegerOverflow,
            backend_id,
            elapsed_ms: 0,
            timeout_ms: 0,
            stderr_excerpt: format!(
                "rule '{}': integer overflow: {detail}; Int arithmetic is exact over i64, so the verdict cannot be decided",
                rule.name
            ),
        }),
        blind_spots: Vec::new(),
        entities_evaluated: None,
    }
}

/// Evaluates a formal `.siv` rule directly over the projected SQLite `TEMP` tables
/// (ADR-005 Declarative Back-end — L2-exact by construction).
///
/// `Int` arithmetic is exact over `i64`: if any `+`, `-`, scalar `*` or `sum` needs a value
/// outside `i64`, the verdict is `ERROR` (`ErrorKind::IntegerOverflow`), never `PASS`/`FAIL`.
pub fn eval_declarative_rule(
    conn: &Connection,
    model: &MergedModel,
    rule: &MergedRule,
    summary: &str,
) -> Result<BackendVerdict> {
    register_checked_arithmetic(conn)?;
    let mut ctx = SqlCtx {
        model,
        next_alias: 0,
        reach_tables: BTreeMap::new(),
        cyc_tables: BTreeMap::new(),
        prep: Vec::new(),
        seed_all_depth: 0,
    };

    let sql = ctx.build_violation_query(rule)?;
    let cov_sql = ctx.build_coverage_query(rule)?;
    for step in &ctx.prep {
        match step {
            Prep::Sql(ddl) => conn.execute_batch(ddl)?,
            Prep::CyclicNodes { table, rel } => materialize_cyclic_nodes(conn, table, rel)?,
        }
    }

    let (mut findings, entities_evaluated) =
        match run_rule_queries(conn, rule, summary, &sql, cov_sql.as_deref()) {
            Ok(r) => r,
            Err(e) => {
                return match overflow_detail(&e) {
                    Some(detail) => Ok(overflow_verdict(rule, &detail)),
                    None => Err(e.into()),
                };
            }
        };
    if !findings.is_empty() {
        append_cycle_witnesses(conn, rule, &mut findings)?;
    }

    let status = if findings.is_empty() {
        VerdictStatus::Pass
    } else {
        VerdictStatus::Fail
    };

    Ok(BackendVerdict {
        backend_id: format!("declarative:{}", rule.name),
        rule: rule.name.clone(),
        regime: Regime::ExactStatic,
        l2_tier: L2Tier::DeclarativeExact,
        status,
        blocking_no_evidence: false,
        findings,
        error: None,
        blind_spots: Vec::new(),
        entities_evaluated,
    })
}

/// Runs the violation query and the coverage query; any SQL failure is returned unclassified.
fn run_rule_queries(
    conn: &Connection,
    rule: &MergedRule,
    summary: &str,
    sql: &str,
    cov_sql: Option<&str>,
) -> rusqlite::Result<(Vec<Finding>, Option<usize>)> {
    let mut stmt = conn.prepare(sql)?;
    // Columns: one id per top-level `for` variable (none for a global rule, which selects the
    // `__system__` marker instead), then the first entity's `source_file` and `line`.
    let arity = rule.for_vars.len().max(1);
    let rows = stmt.query_map([], |row| {
        let ids = (0..arity)
            .map(|i| row.get::<_, String>(i))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((
            ids,
            row.get::<_, String>(arity)?,
            row.get::<_, i64>(arity + 1)?.max(0) as usize,
        ))
    })?;

    let mut findings = Vec::new();
    for r in rows {
        let (mut ids, source_file, line) = r?;
        let entity_id = ids[0].clone();
        let (message, tuple) = if rule.for_vars.is_empty() {
            (
                format!("{summary} (violating entity: {entity_id})"),
                Vec::new(),
            )
        } else if ids.len() == 1 {
            (
                format!("{summary} (violating entity: {entity_id})"),
                std::mem::take(&mut ids),
            )
        } else {
            (
                format!(
                    "{summary} (violating entity: {entity_id}; tuple: {})",
                    ids.join(", ")
                ),
                std::mem::take(&mut ids),
            )
        };
        findings.push(Finding {
            rule: rule.name.clone(),
            entity_id,
            tuple,
            fingerprint: String::new(),
            message,
            source_file,
            line,
        });
    }

    let entities_evaluated = match cov_sql {
        Some(q) => {
            let n: i64 = conn.query_row(q, [], |row| row.get(0))?;
            Some(n.max(0) as usize)
        }
        None => None,
    };
    Ok((findings, entities_evaluated))
}

/// Work to do before the rule's queries run, in order.
enum Prep {
    /// SQL statements (reach-table DDL).
    Sql(String),
    /// Fill temp table `table(id)` with the nodes of relation `rel` that lie on a directed cycle
    /// (Tarjan SCC in Rust, see [`graph`]).
    CyclicNodes { table: String, rel: String },
}

/// `(via, avoiding, seed type)`: one materialized reach table per distinct triple.
type ReachKey = (String, Option<String>, Option<String>);

struct SqlCtx<'a> {
    model: &'a MergedModel,
    next_alias: usize,
    reach_tables: BTreeMap<ReachKey, String>,
    cyc_tables: BTreeMap<String, String>,
    prep: Vec<Prep>,
    /// Non-zero while lowering a context where a variable's static type is not a sound bound on its
    /// values (exception `when` guards re-type the target variable); `reaches` then seeds from
    /// every node instead of from the members of the source variable's type.
    seed_all_depth: usize,
}

/// Loads the edges of relation `rel` and returns the graph over them.
fn load_graph(conn: &Connection, rel: &str) -> rusqlite::Result<graph::Graph> {
    let mut stmt =
        conn.prepare_cached("SELECT from_id, to_id FROM mm_rels WHERE canonical_rel = ?1")?;
    let edges = stmt
        .query_map([rel], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(graph::Graph::from_edges(&edges))
}

/// Creates temp table `table(id)` holding every node of `rel` that lies on a directed cycle
/// (self-loops included): exactly the `x` with `reaches(x, x, via: rel)`.
fn materialize_cyclic_nodes(conn: &Connection, table: &str, rel: &str) -> rusqlite::Result<()> {
    let g = load_graph(conn, rel)?;
    let cyclic = g.cyclic_nodes();
    conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS temp.{table}; \
         CREATE TEMP TABLE {table} (id TEXT PRIMARY KEY) WITHOUT ROWID; \
         SAVEPOINT siv_cyc;"
    ))?;
    let filled = (|| {
        let mut ins = conn.prepare(&format!("INSERT INTO temp.{table} (id) VALUES (?1)"))?;
        for (i, _) in cyclic.iter().enumerate().filter(|(_, c)| **c) {
            ins.execute([g.name(i as u32)])?;
        }
        Ok(())
    })();
    match filled {
        Ok(()) => conn.execute_batch("RELEASE siv_cyc"),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO siv_cyc; RELEASE siv_cyc");
            Err(e)
        }
    }
}

/// The `(relation, type)` of every `acyclic(rel)` conjunct of the rule's top-level formula, i.e.
/// the conjuncts of the shape the front end lowers `acyclic` to:
/// `forall x: T. not reaches(x, x, via: rel)`. Only these get a cycle witness in their FAIL
/// message; for an `acyclic` buried under other connectives the witness could name a cycle that
/// is not what made the rule fail.
fn top_level_acyclic(f: &CoreFormula, out: &mut Vec<(String, String)>) {
    match f {
        CoreFormula::And(parts) => parts.iter().for_each(|p| top_level_acyclic(p, out)),
        CoreFormula::Forall { var, ty, body } => {
            if let CoreFormula::Not(inner) = body.as_ref()
                && let CoreFormula::Reaches {
                    from,
                    to,
                    via,
                    avoiding: None,
                } = inner.as_ref()
                && from == var
                && to == var
            {
                out.push((via.clone(), ty.clone()));
            }
        }
        _ => {}
    }
}

/// Maximum number of nodes of a cycle witness printed in a message (longer cycles are elided).
const WITNESS_MAX_NODES: usize = 12;

/// Formats a cycle `[a, b, .., a]` as `a -> b -> .. -> a`, eliding the middle of a long one.
fn format_cycle(path: &[&str]) -> String {
    if path.len() <= WITNESS_MAX_NODES {
        return path.join(" -> ");
    }
    let head = &path[..WITNESS_MAX_NODES - 2];
    format!(
        "{} -> ... -> {} ({} edges)",
        head.join(" -> "),
        path[path.len() - 1],
        path.len() - 1
    )
}

/// For a failed rule whose top level is (a conjunction containing) `acyclic(rel)`, appends one
/// concrete, deterministic cycle of `rel` to each finding: a shortest cycle through the
/// lexicographically smallest cyclic member of the relation's type.
fn append_cycle_witnesses(
    conn: &Connection,
    rule: &MergedRule,
    findings: &mut [Finding],
) -> Result<()> {
    let mut acyclic = Vec::new();
    top_level_acyclic(&rule.formula, &mut acyclic);
    acyclic.sort();
    acyclic.dedup();
    let mut witnesses = Vec::new();
    for (rel, ty) in &acyclic {
        let g = load_graph(conn, rel)?;
        let cyclic = g.cyclic_nodes();
        let mut members = conn.prepare_cached(
            "SELECT 1 FROM mm_members WHERE canonical_type = ?1 AND entity_id = ?2",
        )?;
        for (i, _) in cyclic.iter().enumerate().filter(|(_, c)| **c) {
            if !members.exists(rusqlite::params![ty, g.name(i as u32)])? {
                continue;
            }
            let cycle = g.cycle_through(i as u32);
            let names: Vec<&str> = cycle.iter().map(|&v| g.name(v)).collect();
            witnesses.push(format!("cycle in '{rel}': {}", format_cycle(&names)));
            break;
        }
    }
    if !witnesses.is_empty() {
        let suffix = format!(" [{}]", witnesses.join("; "));
        for f in findings {
            f.message.push_str(&suffix);
        }
    }
    Ok(())
}

impl<'a> SqlCtx<'a> {
    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_alias;
        self.next_alias += 1;
        format!("{prefix}_{id}")
    }

    /// Counts the rule's actual evaluation domain: tuples over leading `Forall` quantifiers that
    /// are not exempted and satisfy any `when` guard. For bare invariants with no top-level
    /// `Forall` (e.g. `assert not exists ...`), returns `None` (unknown coverage) so
    /// `--strict-coverage` fails closed instead of reporting a misleading metamodel union count.
    fn build_coverage_query(&mut self, rule: &MergedRule) -> Result<Option<String>> {
        let mut inner = &rule.formula;
        let mut peeled = Vec::new();
        while let CoreFormula::Forall { var, ty, body } = inner {
            peeled.push((var.clone(), ty.clone()));
            inner = body.as_ref();
        }

        if peeled.is_empty() {
            // Top-level unnegated existential (`assert exists x: T where P`): count matching witnesses
            let mut ex_inner = &rule.formula;
            let mut ex_peeled = Vec::new();
            while let CoreFormula::Exists { var, ty, body } = ex_inner {
                ex_peeled.push((var.clone(), ty.clone()));
                ex_inner = body.as_ref();
            }
            if ex_peeled.is_empty() {
                return Ok(None);
            }
            let mut var_cols: HashMap<String, String> = HashMap::new();
            let mut var_types: HashMap<String, String> = HashMap::new();
            let mut from_parts = Vec::new();
            let mut where_parts = Vec::new();
            for (vname, vty) in &ex_peeled {
                let alias = self.fresh("em");
                from_parts.push(format!("mm_members {alias}"));
                where_parts.push(format!("{alias}.canonical_type = {}", sql_str(vty)));
                var_cols.insert(vname.clone(), format!("{alias}.entity_id"));
                var_types.insert(vname.clone(), vty.clone());
            }
            let body_sql = self.lower_formula(ex_inner, &var_cols, &var_types)?;
            where_parts.push(format!("(COALESCE(({body_sql}), 0) != 0)"));
            return Ok(Some(format!(
                "SELECT COUNT(*) FROM {} WHERE {}",
                from_parts.join(" CROSS JOIN "),
                where_parts.join(" AND ")
            )));
        }

        let mut var_cols: HashMap<String, String> = HashMap::new();
        let mut var_types: HashMap<String, String> = HashMap::new();
        let mut from_parts = Vec::new();
        let mut where_parts = Vec::new();

        for (vname, vty) in &peeled {
            let alias = self.fresh("cm");
            from_parts.push(format!("mm_members {alias}"));
            where_parts.push(format!("{alias}.canonical_type = {}", sql_str(vty)));
            var_cols.insert(vname.clone(), format!("{alias}.entity_id"));
            var_types.insert(vname.clone(), vty.clone());
        }

        for &eidx in &rule.exception_indices {
            let exc: &AppliedException = &self.model.exceptions[eidx];
            if let Some(col_expr) = var_cols.get(&exc.target_var) {
                let bc_check = format!(
                    "EXISTS (SELECT 1 FROM mm_bound_classes bc WHERE bc.bc_id = {} AND bc.entity_id = {col_expr})",
                    sql_str(&exc.bound_class_id)
                );
                let exc_cond = if let Some(ref w) = exc.when_guard {
                    let mut exc_vtypes = var_types.clone();
                    if let Some(bc) = self
                        .model
                        .bound_classes
                        .iter()
                        .find(|b| b.id == exc.bound_class_id)
                        && let Some(t0) = bc.targets.first()
                    {
                        exc_vtypes.insert(exc.target_var.clone(), t0.clone());
                    }
                    self.seed_all_depth += 1;
                    let wsql = self.lower_formula(w, &var_cols, &exc_vtypes);
                    self.seed_all_depth -= 1;
                    let wsql = wsql?;
                    format!("({bc_check} AND ({wsql}))")
                } else {
                    bc_check
                };
                where_parts.push(format!("NOT ({exc_cond})"));
            }
        }

        if let Some(ref w) = rule.when_guard {
            let wsql = self.lower_formula(w, &var_cols, &var_types)?;
            where_parts.push(format!("(COALESCE(({wsql}), 0) != 0)"));
        }

        Ok(Some(format!(
            "SELECT COUNT(*) FROM {} WHERE {}",
            from_parts.join(" CROSS JOIN "),
            where_parts.join(" AND ")
        )))
    }

    fn build_violation_query(&mut self, rule: &MergedRule) -> Result<String> {
        // Peel top-level `Forall`s matching `rule.for_vars` so we select concrete violating entities
        let mut inner = &rule.formula;
        let mut peeled = Vec::new();
        for _ in 0..rule.for_vars.len() {
            if let CoreFormula::Forall { var, ty, body } = inner {
                peeled.push((var.clone(), ty.clone()));
                inner = body.as_ref();
            } else {
                break;
            }
        }

        if peeled.len() != rule.for_vars.len() {
            return Err(RunnerError::Lowering(format!(
                "rule '{}' declares {} top-level `for` variable(s) but its formula quantifies {}; \
                 the violating tuple cannot be reported",
                rule.name,
                rule.for_vars.len(),
                peeled.len()
            )));
        }

        let query_body = if peeled.is_empty() {
            let cond = self.lower_formula(inner, &HashMap::new(), &HashMap::new())?;
            format!("SELECT '{GLOBAL_ENTITY_ID}', '', 0 WHERE COALESCE(({cond}), 0) = 0")
        } else {
            let mut var_cols: HashMap<String, String> = HashMap::new();
            let mut var_types: HashMap<String, String> = HashMap::new();
            let mut from_parts = Vec::new();
            let mut where_parts = Vec::new();
            let mut first_alias = String::new();

            for (idx, (vname, vty)) in peeled.iter().enumerate() {
                let alias = self.fresh("m");
                if idx == 0 {
                    first_alias = alias.clone();
                }
                from_parts.push(format!("mm_members {alias}"));
                where_parts.push(format!("{alias}.canonical_type = {}", sql_str(vty)));
                var_cols.insert(vname.clone(), format!("{alias}.entity_id"));
                var_types.insert(vname.clone(), vty.clone());
            }

            // Apply attached typed exceptions (`exceptions.siv`)
            for &eidx in &rule.exception_indices {
                let exc: &AppliedException = &self.model.exceptions[eidx];
                if let Some(col_expr) = var_cols.get(&exc.target_var) {
                    let bc_check = format!(
                        "EXISTS (SELECT 1 FROM mm_bound_classes bc WHERE bc.bc_id = {} AND bc.entity_id = {col_expr})",
                        sql_str(&exc.bound_class_id)
                    );
                    let exc_cond = if let Some(ref w) = exc.when_guard {
                        let mut exc_vtypes = var_types.clone();
                        if let Some(bc) = self
                            .model
                            .bound_classes
                            .iter()
                            .find(|b| b.id == exc.bound_class_id)
                            && let Some(t0) = bc.targets.first()
                        {
                            exc_vtypes.insert(exc.target_var.clone(), t0.clone());
                        }
                        self.seed_all_depth += 1;
                        let wsql = self.lower_formula(w, &var_cols, &exc_vtypes);
                        self.seed_all_depth -= 1;
                        let wsql = wsql?;
                        format!("({bc_check} AND ({wsql}))")
                    } else {
                        bc_check
                    };
                    where_parts.push(format!("NOT ({exc_cond})"));
                }
            }

            let inner_sql = self.lower_formula(inner, &var_cols, &var_types)?;
            where_parts.push(format!("COALESCE(({inner_sql}), 0) = 0"));

            // One row per violating tuple: the ids of ALL top-level `for` variables, in
            // declaration order (ADR-013), plus the first entity's location. Ordered so the
            // report (and every fingerprint-derived file) is deterministic.
            let ent_alias = self.fresh("e");
            let id_cols: Vec<String> = peeled.iter().map(|(v, _)| var_cols[v].clone()).collect();
            let ordinals: Vec<String> = (1..=id_cols.len()).map(|i| i.to_string()).collect();
            format!(
                "SELECT DISTINCT {}, COALESCE({ent_alias}.source_file, ''), COALESCE({ent_alias}.line, 0) \
                 FROM {} \
                 LEFT JOIN mm_entities {ent_alias} ON {ent_alias}.id = {first_alias}.entity_id \
                 WHERE {} ORDER BY {}",
                id_cols.join(", "),
                from_parts.join(" CROSS JOIN "),
                where_parts.join(" AND "),
                ordinals.join(", ")
            )
        };

        Ok(query_body)
    }

    fn lower_formula(
        &mut self,
        f: &CoreFormula,
        var_cols: &HashMap<String, String>,
        var_types: &HashMap<String, String>,
    ) -> Result<String> {
        match f {
            CoreFormula::BoolLit(b) => Ok(if *b { "1=1" } else { "1=0" }.to_string()),
            CoreFormula::Not(inner) => {
                let s = self.lower_formula(inner, var_cols, var_types)?;
                Ok(format!("(COALESCE(({s}), 0) = 0)"))
            }
            CoreFormula::And(parts) => {
                if parts.is_empty() {
                    return Ok("1=1".to_string());
                }
                let mut sqls = Vec::with_capacity(parts.len());
                for p in parts {
                    sqls.push(format!("({})", self.lower_formula(p, var_cols, var_types)?));
                }
                Ok(format!("({})", sqls.join(" AND ")))
            }
            CoreFormula::Or(parts) => {
                if parts.is_empty() {
                    return Ok("1=0".to_string());
                }
                let mut sqls = Vec::with_capacity(parts.len());
                for p in parts {
                    sqls.push(format!("({})", self.lower_formula(p, var_cols, var_types)?));
                }
                Ok(format!("({})", sqls.join(" OR ")))
            }
            CoreFormula::Implies(a, b) => {
                let sa = self.lower_formula(a, var_cols, var_types)?;
                let sb = self.lower_formula(b, var_cols, var_types)?;
                Ok(format!(
                    "((COALESCE(({sa}), 0) = 0) OR (COALESCE(({sb}), 0) != 0))"
                ))
            }
            CoreFormula::Exists { var, ty, body } => {
                let alias = self.fresh("ex");
                let mut next_cols = var_cols.clone();
                let mut next_types = var_types.clone();
                next_cols.insert(var.clone(), format!("{alias}.entity_id"));
                next_types.insert(var.clone(), ty.clone());
                // `exists v: T where <bound>.rel(v) and ..`: drive the join from the (indexed)
                // relation tuples of the bound endpoint instead of scanning every member of `T`
                // and probing the relation once per member.
                let mut conjuncts = Vec::new();
                flatten_and(body, &mut conjuncts);
                if let Some((pos, drv)) = conjuncts
                    .iter()
                    .enumerate()
                    .find_map(|(i, c)| rel_driver(c, var, var_cols).map(|d| (i, d)))
                {
                    let ra = self.fresh("rd");
                    let (bound_side, new_side) = if drv.new_var_is_target {
                        ("from_id", "to_id")
                    } else {
                        ("to_id", "from_id")
                    };
                    let mut rest = Vec::new();
                    for (i, c) in conjuncts.iter().enumerate() {
                        if i != pos {
                            let sql = self.lower_formula(c, &next_cols, &next_types)?;
                            rest.push(format!("({sql})"));
                        }
                    }
                    let rest = if rest.is_empty() {
                        "1=1".to_string()
                    } else {
                        rest.join(" AND ")
                    };
                    return Ok(format!(
                        "EXISTS (SELECT 1 FROM mm_rels {ra} CROSS JOIN mm_members {alias} \
                         ON {alias}.canonical_type = {} AND {alias}.entity_id = {ra}.{new_side} \
                         WHERE {ra}.canonical_rel = {} AND {ra}.{bound_side} = {} AND ({rest}))",
                        sql_str(ty),
                        sql_str(&drv.rel),
                        drv.bound_col
                    ));
                }
                let bsql = self.lower_formula(body, &next_cols, &next_types)?;
                Ok(format!(
                    "EXISTS (SELECT 1 FROM mm_members {alias} WHERE {alias}.canonical_type = {} AND ({bsql}))",
                    sql_str(ty)
                ))
            }
            CoreFormula::Forall { var, ty, body } => {
                let alias = self.fresh("fa");
                let mut next_cols = var_cols.clone();
                let mut next_types = var_types.clone();
                next_cols.insert(var.clone(), format!("{alias}.entity_id"));
                next_types.insert(var.clone(), ty.clone());
                let bsql = self.lower_formula(body, &next_cols, &next_types)?;
                Ok(format!(
                    "NOT EXISTS (SELECT 1 FROM mm_members {alias} WHERE {alias}.canonical_type = {} AND (COALESCE(({bsql}), 0) = 0))",
                    sql_str(ty)
                ))
            }
            CoreFormula::Rel {
                name,
                receiver,
                args,
            } => {
                let from_col = var_cols.get(receiver).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound variable '{receiver}' in relation"))
                })?;
                let to_var = args.first().ok_or_else(|| {
                    RunnerError::Lowering(format!("relation '{name}' missing target arg"))
                })?;
                let to_col = var_cols.get(to_var).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound variable '{to_var}' in relation"))
                })?;
                let ra = self.fresh("r");
                Ok(format!(
                    "EXISTS (SELECT 1 FROM mm_rels {ra} WHERE {ra}.canonical_rel = {} AND {ra}.from_id = {from_col} AND {ra}.to_id = {to_col})",
                    sql_str(name)
                ))
            }
            CoreFormula::Reaches {
                from,
                to,
                via,
                avoiding,
            } => {
                let from_col = var_cols.get(from).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound variable '{from}' in reaches()"))
                })?;
                let to_col = var_cols.get(to).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound variable '{to}' in reaches()"))
                })?;
                if from == to && avoiding.is_none() {
                    // `reaches(x, x)` (what `acyclic` lowers to) holds iff `x` lies on a directed
                    // cycle: answered from the Tarjan-computed set of cyclic nodes, never from a
                    // transitive closure.
                    let cyc = self.ensure_cyclic_table(via);
                    let ra = self.fresh("cy");
                    return Ok(format!(
                        "EXISTS (SELECT 1 FROM {cyc} {ra} WHERE {ra}.id = {from_col})"
                    ));
                }
                // Seed the closure only from nodes that can be the source: the members of the
                // source variable's type.
                let seed_ty = if self.seed_all_depth == 0 {
                    var_types.get(from).cloned()
                } else {
                    None
                };
                let tbl = self.ensure_reach_table(via, avoiding.as_deref(), seed_ty);
                let ra = self.fresh("rc");
                Ok(format!(
                    "EXISTS (SELECT 1 FROM {tbl} {ra} WHERE {ra}.src = {from_col} AND {ra}.dst = {to_col})"
                ))
            }
            CoreFormula::Has { var, field } => {
                let col = var_cols.get(var).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound variable '{var}' in has()"))
                })?;
                let aa = self.fresh("h");
                let val_col = self.resolve_attr_sql_col(var_types.get(var), field);
                Ok(format!(
                    "EXISTS (SELECT 1 FROM mm_attrs {aa} WHERE {aa}.entity_id = {col} AND {aa}.attr_name = {} AND {aa}.{val_col} IS NOT NULL)",
                    sql_str(field)
                ))
            }
            CoreFormula::Cmp { op, left, right } => {
                let sl = self.lower_term(left, var_cols, var_types)?;
                let sr = self.lower_term(right, var_cols, var_types)?;
                let sql_op = match op {
                    CoreCmpOp::Eq => "=",
                    CoreCmpOp::Ne => "!=",
                    CoreCmpOp::Lt => "<",
                    CoreCmpOp::Le => "<=",
                    CoreCmpOp::Gt => ">",
                    CoreCmpOp::Ge => ">=",
                };
                // An enum literal on either side of `==`/`!=` is compared with every spelling the
                // stored value may use (`"Variant"`, `"Enum.Variant"`, `"Metamodel.Enum.Variant"`).
                let enum_side = |t: &CoreTerm| match t {
                    CoreTerm::Literal(CoreLit::Enum {
                        enum_canonical,
                        variant,
                    }) => Some((enum_canonical.clone(), variant.clone())),
                    _ => None,
                };
                let raw_cmp = match (op, enum_side(left), enum_side(right)) {
                    (CoreCmpOp::Eq | CoreCmpOp::Ne, _, Some((canon, variant))) => {
                        enum_membership_sql(*op, &sl, &canon, &variant)
                    }
                    (CoreCmpOp::Eq | CoreCmpOp::Ne, Some((canon, variant)), None) => {
                        enum_membership_sql(*op, &sr, &canon, &variant)
                    }
                    _ => format!("(({sl}) {sql_op} ({sr}))"),
                };
                // Strict bivalued semantics: any comparison touching an absent optional field (NULL)
                // evaluates to false (0) rather than propagating SQL NULL into NOT/FORALL.
                Ok(format!("(COALESCE(({raw_cmp}), 0) != 0)"))
            }
        }
    }

    fn lower_term(
        &mut self,
        t: &CoreTerm,
        var_cols: &HashMap<String, String>,
        var_types: &HashMap<String, String>,
    ) -> Result<String> {
        match t {
            CoreTerm::Attr { var, field } => {
                let col = var_cols.get(var).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound variable '{var}' in attr"))
                })?;
                let aa = self.fresh("a");
                // Determine expected column (`val_int`, `val_bool`, `val_text`) from metamodel field type
                let val_col = self.resolve_attr_sql_col(var_types.get(var), field);
                Ok(format!(
                    "(SELECT {aa}.{val_col} FROM mm_attrs {aa} WHERE {aa}.entity_id = {col} AND {aa}.attr_name = {})",
                    sql_str(field)
                ))
            }
            CoreTerm::Var(v) => var_cols
                .get(v)
                .cloned()
                .ok_or_else(|| RunnerError::Lowering(format!("unbound variable '{v}'"))),
            CoreTerm::Literal(lit) => Ok(match lit {
                CoreLit::String(s) => sql_str(s),
                CoreLit::Int(n) => n.to_string(),
                CoreLit::Bool(b) => if *b { "1" } else { "0" }.to_string(),
                CoreLit::Enum { variant, .. } => sql_str(variant),
            }),
            CoreTerm::Arith { op, left, right } => {
                let sl = self.lower_term(left, var_cols, var_types)?;
                let sr = self.lower_term(right, var_cols, var_types)?;
                // Checked `i64` arithmetic (see `register_checked_arithmetic`): a bare `+`/`-`
                // would silently promote an overflowing result to REAL.
                let func = match op {
                    ArithOp::Add => "siv_add",
                    ArithOp::Sub => "siv_sub",
                };
                Ok(format!("{func}(({sl}), ({sr}))"))
            }
            CoreTerm::Scale { coeff, term } => {
                let st = self.lower_term(term, var_cols, var_types)?;
                Ok(format!("siv_mul({coeff}, ({st}))"))
            }
            CoreTerm::Count { var, ty, filter } => {
                let alias = self.fresh("cnt");
                let mut next_cols = var_cols.clone();
                let mut next_types = var_types.clone();
                next_cols.insert(var.clone(), format!("{alias}.entity_id"));
                next_types.insert(var.clone(), ty.clone());
                let extra = match filter {
                    Some(f) => {
                        format!(" AND ({})", self.lower_formula(f, &next_cols, &next_types)?)
                    }
                    None => String::new(),
                };
                Ok(format!(
                    "(SELECT COUNT(*) FROM mm_members {alias} WHERE {alias}.canonical_type = {}{extra})",
                    sql_str(ty)
                ))
            }
            CoreTerm::Aggregate {
                kind,
                value,
                var,
                ty,
                filter,
            } => {
                let alias = self.fresh("agg");
                let mut next_cols = var_cols.clone();
                let mut next_types = var_types.clone();
                next_cols.insert(var.clone(), format!("{alias}.entity_id"));
                next_types.insert(var.clone(), ty.clone());
                let val_sql = self.lower_term(value, &next_cols, &next_types)?;
                let extra = match filter {
                    Some(f) => {
                        format!(" AND ({})", self.lower_formula(f, &next_cols, &next_types)?)
                    }
                    None => String::new(),
                };
                let fn_name = match kind {
                    AggKind::Sum => "COALESCE(siv_sum",
                    AggKind::Min => "COALESCE(MIN",
                    AggKind::Max => "COALESCE(MAX",
                };
                Ok(format!(
                    "(SELECT {fn_name}({val_sql}), 0) FROM mm_members {alias} WHERE {alias}.canonical_type = {}{extra})",
                    sql_str(ty)
                ))
            }
        }
    }

    fn resolve_attr_sql_col(&self, var_ty: Option<&String>, field: &str) -> &'static str {
        if let Some(vt) = var_ty
            && let Some(fields) = self.model.env.entity_fields.get(vt)
            && let Some(finfo) = fields.get(field)
        {
            return match finfo.ty {
                Ty::Prim(PrimType::Int) => "val_int",
                Ty::Prim(PrimType::Bool) => "val_bool",
                _ => "val_text",
            };
        }
        // Fallback: search across metamodels (for cross-metamodel exception `when` guards)
        for fields in self.model.env.entity_fields.values() {
            if let Some(finfo) = fields.get(field) {
                return match finfo.ty {
                    Ty::Prim(PrimType::Int) => "val_int",
                    Ty::Prim(PrimType::Bool) => "val_bool",
                    _ => "val_text",
                };
            }
        }
        "val_text"
    }

    /// Temp table `mm_cyc_N(id)` of the nodes of `via` that lie on a directed cycle.
    fn ensure_cyclic_table(&mut self, via: &str) -> String {
        if let Some(t) = self.cyc_tables.get(via) {
            return t.clone();
        }
        let table = format!("mm_cyc_{}", self.cyc_tables.len());
        self.cyc_tables.insert(via.to_string(), table.clone());
        self.prep.push(Prep::CyclicNodes {
            table: table.clone(),
            rel: via.to_string(),
        });
        table
    }

    /// Temp table `mm_reach_N(src, dst)`: `dst` is reachable from `src` through >= 1 `via` edge
    /// (none of whose *intermediate* nodes is an `avoiding` member), for every `src` that is a
    /// member of `seed_ty` (every node when `None`). It is built by a recursive CTE seeded only
    /// from those sources, with `UNION` (not `UNION ALL`) so cycles terminate, joining the
    /// `(canonical_rel, from_id, to_id)` index of `mm_rels`.
    ///
    /// `avoiding` semantics (unchanged): the first edge is unrestricted, so a source may itself be
    /// an `avoiding` node and a target may be one; but no edge leaves an `avoiding` node reached
    /// mid-path.
    fn ensure_reach_table(
        &mut self,
        via: &str,
        avoiding: Option<&str>,
        seed_ty: Option<String>,
    ) -> String {
        let key = (via.to_string(), avoiding.map(String::from), seed_ty);
        if let Some(name) = self.reach_tables.get(&key) {
            return name.clone();
        }
        let idx = self.reach_tables.len();
        let tbl = format!("mm_reach_{idx}");
        let cte_name = format!("{tbl}_cte");
        let rel = sql_str(via);
        let base = match &key.2 {
            Some(ty) => format!(
                "SELECT e.from_id, e.to_id FROM mm_members s CROSS JOIN mm_rels e \
                 ON e.canonical_rel = {rel} AND e.from_id = s.entity_id WHERE s.canonical_type = {}",
                sql_str(ty)
            ),
            None => format!("SELECT from_id, to_id FROM mm_rels WHERE canonical_rel = {rel}"),
        };
        // With `avoiding`, pre-filter the step edges (excluding edges out of `avoiding` nodes)
        // into an indexed temp table BEFORE the recursive CTE so SQLite never flips the recursive
        // join order around a correlated `NOT EXISTS` subquery. Without it, the CTE joins the
        // `mm_rels` index directly.
        let (step_ddl, step_tbl, step_filter) = match avoiding {
            Some(av) => {
                let step = format!("mm_step_{idx}");
                (
                    format!(
                        "DROP TABLE IF EXISTS temp.{step}; \
                         CREATE TEMP TABLE {step} (from_id TEXT NOT NULL, to_id TEXT NOT NULL, PRIMARY KEY (from_id, to_id)) WITHOUT ROWID; \
                         INSERT OR IGNORE INTO temp.{step} (from_id, to_id) \
                         SELECT from_id, to_id FROM mm_rels WHERE canonical_rel = {rel} \
                         AND NOT EXISTS (SELECT 1 FROM mm_members av WHERE av.canonical_type = {} AND av.entity_id = from_id); ",
                        sql_str(av)
                    ),
                    format!("temp.{step}"),
                    String::new(),
                )
            }
            // `mm_rels` holds every relation: restrict the step to this one.
            None => (
                String::new(),
                "mm_rels".to_string(),
                format!(" AND e.canonical_rel = {rel}"),
            ),
        };
        let ddl = format!(
            "{step_ddl}\
             DROP TABLE IF EXISTS temp.{tbl}; \
             CREATE TEMP TABLE {tbl} (src TEXT NOT NULL, dst TEXT NOT NULL, PRIMARY KEY (src, dst)) WITHOUT ROWID; \
             WITH RECURSIVE {cte_name}(src, dst) AS (\
               {base} \
               UNION \
               SELECT r.src, e.to_id FROM {cte_name} r \
               CROSS JOIN {step_tbl} e ON e.from_id = r.dst{step_filter}\
             ) \
             INSERT OR IGNORE INTO temp.{tbl} (src, dst) SELECT src, dst FROM {cte_name};"
        );
        self.reach_tables.insert(key, tbl.clone());
        self.prep.push(Prep::Sql(ddl));
        tbl
    }
}

/// Flattens nested conjunctions: the conjuncts of `f` (just `f` when it is not an `And`).
fn flatten_and<'f>(f: &'f CoreFormula, out: &mut Vec<&'f CoreFormula>) {
    match f {
        CoreFormula::And(parts) => parts.iter().for_each(|p| flatten_and(p, out)),
        other => out.push(other),
    }
}

/// A relation atom of an `exists` body that links the new variable to an already-bound one.
struct RelDriver {
    rel: String,
    /// SQL column of the bound endpoint.
    bound_col: String,
    /// `true` for `bound.rel(new)`, `false` for `new.rel(bound)`.
    new_var_is_target: bool,
}

/// `Some` when `c` is `bound.rel(v)` or `v.rel(bound)` for the quantified variable `v` and a
/// variable `bound` that is already bound in `var_cols` (and is not `v` itself).
fn rel_driver(c: &CoreFormula, v: &str, var_cols: &HashMap<String, String>) -> Option<RelDriver> {
    let CoreFormula::Rel {
        name,
        receiver,
        args,
    } = c
    else {
        return None;
    };
    let [target] = args.as_slice() else {
        return None;
    };
    if target == v && receiver != v {
        Some(RelDriver {
            rel: name.clone(),
            bound_col: var_cols.get(receiver)?.clone(),
            new_var_is_target: true,
        })
    } else if receiver == v && target != v {
        Some(RelDriver {
            rel: name.clone(),
            bound_col: var_cols.get(target)?.clone(),
            new_var_is_target: false,
        })
    } else {
        None
    }
}

/// `value IN (spellings)` / `value NOT IN (spellings)` for an enum literal: extractors may store a
/// variant bare, as `Enum.Variant`, or as `Metamodel.Enum.Variant`, and all denote the same value.
fn enum_membership_sql(
    op: CoreCmpOp,
    value_sql: &str,
    enum_canonical: &str,
    variant: &str,
) -> String {
    let short_enum = enum_canonical.rsplit('.').next().unwrap_or(enum_canonical);
    let spellings = [
        variant.to_string(),
        format!("{short_enum}.{variant}"),
        format!("{enum_canonical}.{variant}"),
    ];
    let list = spellings
        .iter()
        .map(|s| sql_str(s))
        .collect::<Vec<_>>()
        .join(", ");
    let kw = if op == CoreCmpOp::Eq { "IN" } else { "NOT IN" };
    format!("(({value_sql}) {kw} ({list}))")
}

fn sql_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The violation SQL the declarative back-end generates for `invariant` over a small metamodel.
    fn violation_sql(invariant: &str) -> String {
        let src = format!(
            "metamodel M {{\n  entity N {{ w: Int }}\n  subset S of N\n  relation N.calls(N)\n}}\n\
             rule m.r on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ {invariant} }}\n}}\n"
        );
        let file = siv_lang::parse_file("t.siv", &src).unwrap();
        let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
        let merged = siv_solver::merge_l0_package(&env, &[file]).unwrap();
        let mut ctx = SqlCtx {
            model: &merged,
            next_alias: 0,
            reach_tables: BTreeMap::new(),
            cyc_tables: BTreeMap::new(),
            prep: Vec::new(),
            seed_all_depth: 0,
        };
        ctx.build_violation_query(&merged.rules[0]).unwrap()
    }

    #[test]
    fn exists_with_a_relation_atom_on_a_bound_variable_is_driven_from_mm_rels() {
        for inv in [
            "for a: S assert exists b: N where a.calls(b) and b.w > 1",
            "for a: S assert exists b: N where b.w > 1 and a.calls(b)",
            "for a: S assert exists b: N where b.calls(a)",
            "for a: S assert exists b: N where a.calls(b) and b.w > 1 and b.calls(a)",
        ] {
            let sql = violation_sql(inv);
            assert!(
                sql.contains("EXISTS (SELECT 1 FROM mm_rels rd_")
                    && sql.contains("CROSS JOIN mm_members ex_"),
                "{inv}: {sql}"
            );
        }
    }

    #[test]
    fn exists_without_a_usable_relation_atom_keeps_the_member_scan() {
        for inv in [
            "for a: S assert exists b: N where b.w > 1",
            "for a: S assert exists b: N where a.calls(b) or b.w > 1",
            "for a: S assert exists b: N where not a.calls(b)",
            "assert exists b: N where b.calls(b)",
        ] {
            let sql = violation_sql(inv);
            assert!(
                sql.contains("EXISTS (SELECT 1 FROM mm_members ex_"),
                "{inv}: {sql}"
            );
            assert!(!sql.contains("mm_rels rd_"), "{inv}: {sql}");
        }
    }

    #[test]
    fn acyclic_lowers_to_the_cycle_table_and_reaches_to_a_seeded_closure() {
        let sql = violation_sql("assert acyclic(calls)");
        assert!(sql.contains("mm_cyc_0"), "{sql}");
        assert!(!sql.contains("mm_reach"), "{sql}");
        let sql = violation_sql("for a: S, b: S forbid a.reaches(b, via: calls)");
        assert!(
            sql.contains("mm_reach_0") && !sql.contains("mm_cyc"),
            "{sql}"
        );
    }

    fn conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        register_checked_arithmetic(&conn).unwrap();
        conn
    }

    fn eval(
        conn: &Connection,
        f: &str,
        a: Option<i64>,
        b: Option<i64>,
    ) -> rusqlite::Result<Option<i64>> {
        conn.query_row(
            &format!("SELECT {f}(?1, ?2)"),
            rusqlite::params![a, b],
            |r| r.get(0),
        )
    }

    fn is_overflow(r: &rusqlite::Result<Option<i64>>) -> bool {
        r.as_ref().err().and_then(overflow_detail).is_some()
    }

    #[test]
    fn add_sub_mul_are_exact_up_to_and_including_the_i64_bounds() {
        let c = conn();
        assert_eq!(
            eval(&c, "siv_add", Some(i64::MAX - 1), Some(1)).unwrap(),
            Some(i64::MAX)
        );
        assert_eq!(
            eval(&c, "siv_add", Some(i64::MIN + 1), Some(-1)).unwrap(),
            Some(i64::MIN)
        );
        assert_eq!(
            eval(&c, "siv_add", Some(i64::MAX), Some(i64::MIN)).unwrap(),
            Some(-1)
        );
        assert_eq!(
            eval(&c, "siv_sub", Some(i64::MIN + 1), Some(1)).unwrap(),
            Some(i64::MIN)
        );
        assert_eq!(
            eval(&c, "siv_sub", Some(-1), Some(i64::MIN)).unwrap(),
            Some(i64::MAX)
        );
        assert_eq!(
            eval(&c, "siv_sub", Some(i64::MAX), Some(i64::MAX)).unwrap(),
            Some(0)
        );
        assert_eq!(
            eval(&c, "siv_mul", Some(2), Some(i64::MAX / 2)).unwrap(),
            Some(i64::MAX - 1)
        );
        assert_eq!(
            eval(&c, "siv_mul", Some(2), Some(i64::MIN / 2)).unwrap(),
            Some(i64::MIN)
        );
        assert_eq!(
            eval(&c, "siv_mul", Some(-1), Some(i64::MAX)).unwrap(),
            Some(-i64::MAX)
        );
        assert_eq!(
            eval(&c, "siv_mul", Some(-1), Some(i64::MIN + 1)).unwrap(),
            Some(i64::MAX)
        );
    }

    #[test]
    fn out_of_range_results_abort_with_an_integer_overflow_error() {
        let c = conn();
        assert!(is_overflow(&eval(&c, "siv_add", Some(i64::MAX), Some(1))));
        assert!(is_overflow(&eval(&c, "siv_add", Some(i64::MIN), Some(-1))));
        assert!(is_overflow(&eval(&c, "siv_sub", Some(i64::MIN), Some(1))));
        assert!(is_overflow(&eval(&c, "siv_sub", Some(0), Some(i64::MIN))));
        assert!(is_overflow(&eval(&c, "siv_mul", Some(2), Some(i64::MAX))));
        assert!(is_overflow(&eval(&c, "siv_mul", Some(-1), Some(i64::MIN))));
        assert!(is_overflow(&eval(
            &c,
            "siv_mul",
            Some(-2),
            Some(i64::MIN / 2)
        )));
        let detail =
            overflow_detail(&eval(&c, "siv_add", Some(i64::MAX), Some(1)).unwrap_err()).unwrap();
        assert!(detail.contains(&format!("{} + 1", i64::MAX)), "{detail}");
    }

    #[test]
    fn null_operands_propagate_without_overflowing() {
        let c = conn();
        assert_eq!(eval(&c, "siv_add", None, Some(i64::MAX)).unwrap(), None);
        assert_eq!(eval(&c, "siv_sub", Some(i64::MIN), None).unwrap(), None);
        assert_eq!(eval(&c, "siv_mul", None, None).unwrap(), None);
    }

    #[test]
    fn non_integer_operands_fail_closed() {
        let c = conn();
        let r: rusqlite::Result<Option<i64>> =
            c.query_row("SELECT siv_add(1.5, 1)", [], |r| r.get(0));
        assert!(r.is_err() && !is_overflow(&r), "{r:?}");
        let r: rusqlite::Result<Option<i64>> =
            c.query_row("SELECT siv_add('1', 1)", [], |r| r.get(0));
        assert!(r.is_err(), "{r:?}");
    }

    fn sum(conn: &Connection, values: &[Option<i64>]) -> rusqlite::Result<Option<i64>> {
        conn.execute_batch("DROP TABLE IF EXISTS v; CREATE TABLE v (ord INTEGER, x INTEGER);")
            .unwrap();
        for (i, v) in values.iter().enumerate() {
            conn.execute(
                "INSERT INTO v VALUES (?1, ?2)",
                rusqlite::params![i as i64, v],
            )
            .unwrap();
        }
        conn.query_row(
            "SELECT siv_sum(x) FROM (SELECT x FROM v ORDER BY ord)",
            [],
            |r| r.get(0),
        )
    }

    #[test]
    fn sum_is_exact_over_i64_and_independent_of_row_order() {
        let c = conn();
        // Two values summing exactly to i64::MAX pass.
        assert_eq!(
            sum(&c, &[Some(i64::MAX - 1), Some(1)]).unwrap(),
            Some(i64::MAX)
        );
        assert_eq!(
            sum(&c, &[Some(i64::MIN + 1), Some(-1)]).unwrap(),
            Some(i64::MIN)
        );
        // Total overflow errors.
        assert!(is_overflow(&sum(&c, &[Some(i64::MAX), Some(1)])));
        assert!(is_overflow(&sum(&c, &[Some(i64::MIN), Some(-1)])));
        assert!(is_overflow(&sum(&c, &[Some(i64::MAX), Some(i64::MAX)])));
        // A partial sum that overflows while the total fits is fine, in every row order.
        assert_eq!(
            sum(&c, &[Some(i64::MAX), Some(6), Some(-i64::MAX)]).unwrap(),
            Some(6)
        );
        assert_eq!(
            sum(&c, &[Some(-i64::MAX), Some(i64::MAX), Some(6)]).unwrap(),
            Some(6)
        );
        assert_eq!(
            sum(
                &c,
                &[
                    Some(6),
                    Some(-i64::MAX),
                    Some(i64::MAX),
                    Some(i64::MAX),
                    Some(-i64::MAX)
                ]
            )
            .unwrap(),
            Some(6)
        );
        // NULLs are ignored; no integers at all is NULL (the SQL wraps it in COALESCE(.., 0)).
        assert_eq!(sum(&c, &[None, Some(3), None]).unwrap(), Some(3));
        assert_eq!(sum(&c, &[None, None]).unwrap(), None);
        assert_eq!(sum(&c, &[]).unwrap(), None);
    }
}
