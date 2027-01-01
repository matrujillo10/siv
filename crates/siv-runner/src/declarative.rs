use crate::error::{Result, RunnerError};
use rusqlite::Connection;
use siv_ir::ast::{AggKind, ArithOp, PrimType};
use siv_ir::ir::{CoreCmpOp, CoreFormula, CoreLit, CoreTerm, previous_base};
use siv_ir::verdict::{
    BackendVerdict, CoverageKind, ErrorDetail, ErrorKind, Finding, L2Tier, Regime, SubjectSnapshot,
    VerdictStatus,
};
use siv_lang::typecheck::Ty;
use siv_solver::merger::{MergedModel, MergedRule};
use std::collections::{BTreeMap, HashMap};

fn members_of(ty: &str) -> &'static str {
    if previous_base(ty).is_some() {
        "mm_previous_members"
    } else {
        "mm_members"
    }
}

mod deferred;
mod explain;
pub(crate) use explain::{Witnesses, witness_formula, witness_order};
mod graph;
#[cfg(test)]
mod plan_probes;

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
pub(crate) fn overflow_detail(e: &rusqlite::Error) -> Option<String> {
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

/// Report overflow only when the retry cannot determine a required result.
/// A decisive witness or counterexample can make the overflowing row irrelevant.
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
                "rule '{}': integer overflow left a required decision unresolved after retry. First overflow observed in the initial query (possibly masked on retry): {detail}",
                rule.name
            ),
        }),
        blind_spots: Vec::new(),
        entities_evaluated: None,
        coverage_kind: CoverageKind::Unknown,
    }
}

/// Evaluates a formal `.siv` rule directly over the projected SQLite `TEMP` tables
/// (ADR-005 Declarative Back-end — L2-exact by construction).
///
/// Arithmetic is checked over `i64`. On overflow, retry with three-valued
/// predicates. Only an unresolved required decision yields
/// `ErrorKind::IntegerOverflow` (ADR-005 amendment 8, ADR-010 amendment 6).
pub fn eval_declarative_rule(
    conn: &Connection,
    model: &MergedModel,
    rule: &MergedRule,
    summary: &str,
) -> Result<BackendVerdict> {
    let evaluation =
        eval_declarative_evidence(conn, model, rule, summary, &mut Default::default(), None)?;
    Ok(apply_scope_exceptions(evaluation))
}

/// Force the recovery plan on ordinary facts in the CLI conformance matrix.
/// This dev-only entry point leaves production evaluation unchanged.
#[cfg(feature = "test-sql-plans")]
#[doc(hidden)]
pub fn eval_deferred_for_test(
    conn: &Connection,
    model: &MergedModel,
    rule: &MergedRule,
    summary: &str,
) -> Result<BackendVerdict> {
    deferred::register(conn)?;
    let mut ctx = SqlCtx::new(model, "", "matrix_");
    ctx.deferred = true;
    let evaluation = query_rule(conn, &mut ctx, rule, summary, &mut Default::default(), true)?;
    Ok(apply_scope_exceptions(evaluation))
}

fn apply_scope_exceptions(mut evaluation: DeclarativeEvaluation) -> BackendVerdict {
    let mut matches = evaluation.matched.into_iter();
    evaluation.raw.findings.retain(|_| {
        matches
            .next()
            .expect("one match list per finding")
            .is_empty()
    });
    if evaluation.raw.status == VerdictStatus::Fail && evaluation.raw.findings.is_empty() {
        evaluation.raw.status = VerdictStatus::Pass;
    }
    evaluation.raw
}

/// The unfiltered declarative findings, and the matching scope exceptions for each finding.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct DeclarativeEvaluation {
    pub witnesses: Witnesses,
    pub raw: BackendVerdict,
    pub matched: Vec<Vec<usize>>,
    pub raw_domain_nonempty: bool,
    pub enumerable_domain: bool,
}

pub(crate) fn eval_declarative_evidence(
    conn: &Connection,
    model: &MergedModel,
    rule: &MergedRule,
    summary: &str,
    timing: &mut crate::profile::Breakdown,
    explain: Option<(
        &crate::tolerances::Exceptions,
        &crate::baseline::BaselineState,
    )>,
) -> Result<DeclarativeEvaluation> {
    if model
        .env
        .rules
        .get(&rule.name)
        .is_some_and(|sig| sig.temporal)
    {
        crate::temporal::require_previous_projection(conn, &rule.name)?;
    }
    register_checked_arithmetic(conn)?;
    let mut ctx = SqlCtx::new(model, "", "");

    let mut evaluation = decide(conn, &mut ctx, rule, summary, timing)?;
    if let Some((exceptions, baselines)) = explain
        && !evaluation.raw.findings.is_empty()
    {
        explain::append(conn, &mut ctx, rule, &mut evaluation, exceptions, baselines);
        timing.mark("explain");
    }
    Ok(evaluation)
}

fn decide(
    conn: &Connection,
    ctx: &mut SqlCtx<'_>,
    rule: &MergedRule,
    summary: &str,
    timing: &mut crate::profile::Breakdown,
) -> Result<DeclarativeEvaluation> {
    // Keep the normal short-circuit queries. Only an arithmetic error
    // triggers a retry, on the same snapshot and prepared graph tables.
    // Never mix partial findings or exception matches from two attempts.
    let detail = match query_rule(conn, ctx, rule, summary, timing, true) {
        Err(RunnerError::Sqlite(e)) => match overflow_detail(&e) {
            Some(detail) => detail,
            None => return Err(e.into()),
        },
        other => return other,
    };
    deferred::register(conn)?;
    ctx.deferred = true;
    match query_rule(conn, ctx, rule, summary, timing, false) {
        Err(RunnerError::Sqlite(e)) if overflow_detail(&e).is_some() => Ok(DeclarativeEvaluation {
            witnesses: Witnesses::Missing,
            raw: overflow_verdict(rule, &detail),
            matched: Vec::new(),
            raw_domain_nonempty: false,
            enumerable_domain: !rule.for_vars.is_empty(),
        }),
        other => other,
    }
}

fn query_rule(
    conn: &Connection,
    ctx: &mut SqlCtx<'_>,
    rule: &MergedRule,
    summary: &str,
    timing: &mut crate::profile::Breakdown,
    prepare_graph: bool,
) -> Result<DeclarativeEvaluation> {
    let sql = ctx.build_violation_query(rule)?;
    let (mut coverage_kind, coverage) = ctx.build_coverage_query(rule)?;
    let raw_domain_check = if rule.exception_indices.is_empty() {
        None
    } else {
        let domain = ctx.raw_domain(rule)?;
        Some(format!("SELECT EXISTS ({})", domain.select("1", None)))
    };
    timing.mark("lower");
    if prepare_graph {
        ctx.prepare(conn)?;
        timing.mark("prepare_graph");
    }

    let limit = ctx
        .model
        .env
        .rules
        .get(&rule.name)
        .and_then(|r| r.baseline_limit.as_ref());
    let results = run_violation_query(conn, rule, summary, &sql, limit);
    timing.mark("violations");
    let (mut findings, matched) = results?;
    let mut entities_evaluated = None;
    if let Some(query) = coverage {
        let count = conn.query_row(&query, [], read_count);
        timing.mark("coverage");
        // The complete tally may require evidence beyond the verdict, e.g.
        // additional existential witnesses. A partial count is misleading.
        // Keep exception-domain checks conclusive for stale-exception policy.
        entities_evaluated = match count {
            Err(e)
                if ctx.deferred && raw_domain_check.is_none() && overflow_detail(&e).is_some() =>
            {
                coverage_kind = CoverageKind::Unknown;
                None
            }
            other => Some(other?),
        };
    }
    let mut raw_domain_nonempty = false;
    if let Some(query) = raw_domain_check {
        let present = conn.query_row(&query, [], |row| row.get(0));
        timing.mark("exception_domain");
        raw_domain_nonempty = present?;
    }
    if !findings.is_empty() {
        append_cycle_witnesses(conn, rule, &mut findings)?;
        timing.mark("witnesses");
    }

    let status = if findings.is_empty() {
        VerdictStatus::Pass
    } else {
        VerdictStatus::Fail
    };

    Ok(DeclarativeEvaluation {
        witnesses: Witnesses::Missing,
        raw: BackendVerdict {
            coverage_kind,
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
        },
        matched,
        raw_domain_nonempty,
        enumerable_domain: !rule.for_vars.is_empty(),
    })
}

// Only computed integer terms can carry a deferred overflow marker.
fn can_overflow(term: &CoreTerm) -> bool {
    match term {
        CoreTerm::Arith { .. }
        | CoreTerm::Scale { .. }
        | CoreTerm::Count { .. }
        | CoreTerm::Aggregate { .. } => true,
        CoreTerm::Literal(_)
        | CoreTerm::Attr { .. }
        | CoreTerm::PreviousAttr { .. }
        | CoreTerm::Var(_) => false,
    }
}

/// A comparison can explain the verdict by itself only when it is the
/// entire assertion (possibly negated). Do not evaluate additional branches
/// of a compound formula just to collect values for display.
fn global_comparison(rule: &MergedRule) -> Option<(CoreCmpOp, &CoreTerm, &CoreTerm, bool)> {
    if !rule.for_vars.is_empty() {
        return None;
    }
    let mut inner = &rule.formula;
    let mut expected = true;
    while let CoreFormula::Not(arg) = inner {
        inner = arg;
        expected = !expected;
    }
    if let CoreFormula::Cmp { op, left, right } = inner
        && (can_overflow(left) || can_overflow(right))
    {
        return Some((*op, left, right, expected));
    }
    None
}

type ViolationRows = (Vec<Finding>, Vec<Vec<usize>>);

/// Each matching condition is selected independently for each raw violation.
fn run_violation_query(
    conn: &Connection,
    rule: &MergedRule,
    summary: &str,
    sql: &str,
    limit: Option<&siv_ir::ast::BaselineLimit>,
) -> rusqlite::Result<ViolationRows> {
    let mut tuple_snapshots = Vec::new();
    if rule
        .for_vars
        .iter()
        .any(|(_, ty)| previous_base(ty).is_some())
    {
        tuple_snapshots = rule
            .for_vars
            .iter()
            .map(|(_, ty)| {
                if previous_base(ty).is_some() {
                    SubjectSnapshot::Previous
                } else {
                    SubjectSnapshot::Current
                }
            })
            .collect();
    }
    let mut stmt = conn.prepare(sql)?;
    let arity = rule.for_vars.len().max(1);
    let measurement = global_comparison(rule);
    let rows = stmt.query_map([], |row| {
        let ids = (0..arity)
            .map(|i| row.get::<_, String>(i))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut matched = Vec::new();
        for (i, &index) in rule.exception_indices.iter().enumerate() {
            if row.get::<_, bool>(arity + 2 + i)? {
                matched.push(index);
            }
        }
        let mut evidence = siv_ir::verdict::FindingEvidence::default();
        if let Some(limit) = limit {
            // Always appended after the identity, source and exception columns.
            let idx = row.as_ref().column_count() - 1;
            evidence.baseline = Some(siv_ir::verdict::BaselineReading {
                field: limit.path(),
                current: row.get(idx)?,
                frozen: None,
            });
        }
        if let Some((op, _, _, expected)) = measurement {
            let idx = arity + 2 + rule.exception_indices.len();
            // Do not turn a missing value or a deferred marker into an integer.
            use rusqlite::types::ValueRef::Integer;
            if let (Integer(left), Integer(right)) = (row.get_ref(idx)?, row.get_ref(idx + 1)?) {
                evidence.comparison = Some(siv_ir::verdict::ObservedComparison {
                    left,
                    operator: op.to_string(),
                    right,
                    expected,
                });
            }
        }
        Ok((
            ids,
            row.get::<_, String>(arity)?,
            row.get::<_, i64>(arity + 1)?.max(0) as usize,
            matched,
            evidence,
        ))
    })?;

    let mut findings = Vec::new();
    let mut exceptions = Vec::new();
    for row in rows {
        let (ids, source_file, line, matched, evidence) = row?;
        let entity_id = ids[0].clone();
        let message = if let Some(cmp) = &evidence.comparison {
            format!(
                "{summary} (observed {} {} {}, expected {})",
                cmp.left, cmp.operator, cmp.right, cmp.expected
            )
        } else if ids.len() <= 1 {
            format!("{summary} (violating entity: {entity_id})")
        } else {
            format!(
                "{summary} (violating entity: {entity_id}; tuple: {})",
                ids.join(", ")
            )
        };
        findings.push(Finding {
            evidence,
            rule: rule.name.clone(),
            entity_id,
            tuple: if rule.for_vars.is_empty() {
                Vec::new()
            } else {
                ids
            },
            tuple_snapshots: tuple_snapshots.clone(),
            fingerprint: String::new(),
            message,
            source_file,
            line,
        });
        exceptions.push(matched);
    }

    Ok((findings, exceptions))
}

/// SQLite returns COUNT(*) as a signed 64-bit integer.
pub(crate) fn read_count(row: &rusqlite::Row<'_>) -> rusqlite::Result<usize> {
    let count: i64 = row.get(0)?;
    usize::try_from(count).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, count))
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
    schema: &'static str,
    prefix: &'static str,
    next_alias: usize,
    reach_tables: BTreeMap<ReachKey, String>,
    cyc_tables: BTreeMap<String, String>,
    prep: Vec<Prep>,
    /// Non-zero while lowering a context where a variable's static type is not a sound bound on its
    /// values (exception `when` guards re-type the target variable); `reaches` then seeds from
    /// every node instead of from the members of the source variable's type.
    seed_all_depth: usize,
    deferred: bool,
}

/// Loads the edges of relation `rel` and returns the graph over them.
fn load_graph(conn: &Connection, schema: &str, rel: &str) -> rusqlite::Result<graph::Graph> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT from_id, to_id FROM {schema}mm_rels WHERE canonical_rel = ?1"
    ))?;
    let edges = stmt
        .query_map([rel], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(graph::Graph::from_edges(&edges))
}

/// Creates temp table `table(id)` holding every node of `rel` that lies on a directed cycle
/// (self-loops included): exactly the `x` with `reaches(x, x, via: rel)`.
fn materialize_cyclic_nodes(
    conn: &Connection,
    schema: &str,
    table: &str,
    rel: &str,
) -> rusqlite::Result<()> {
    let g = load_graph(conn, schema, rel)?;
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
    if let CoreFormula::And(parts) = f {
        for part in parts {
            top_level_acyclic(part, out);
        }
    } else if let Some((via, ty)) = acyclic_relation(f) {
        out.push((via.to_owned(), ty.to_owned()));
    }
}

fn acyclic_relation(f: &CoreFormula) -> Option<(&str, &str)> {
    if let CoreFormula::Forall { var, ty, body } = f
        && let CoreFormula::Not(inner) = body.as_ref()
        && let CoreFormula::Reaches {
            from,
            to,
            via,
            avoiding: None,
        } = inner.as_ref()
        && from == var
        && to == var
    {
        Some((via, ty))
    } else {
        None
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
    // A per-entity `for x: T forbid reaches(x, x, ...)` can lower to the
    // same formula. A witness from one component would mislabel another.
    if !rule.for_vars.is_empty() {
        return Ok(());
    }
    let [finding] = findings else {
        return Ok(());
    };
    let mut acyclic = Vec::new();
    top_level_acyclic(&rule.formula, &mut acyclic);
    acyclic.sort();
    acyclic.dedup();
    let mut witnesses = Vec::new();
    for (rel, ty) in &acyclic {
        let g = load_graph(conn, "", rel)?;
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
            if finding.source_file.is_empty() {
                let mut source = conn.prepare_cached(
                    "SELECT source_file, line FROM mm_entities
                     WHERE id = ?1 AND length(trim(source_file)) > 0 AND line > 0",
                )?;
                // Search in witness order, skipping the repeated closing node.
                // Keep the global identity even if none has a location.
                for id in &names[..names.len() - 1] {
                    let mut rows = source.query([id])?;
                    if let Some(row) = rows.next()? {
                        finding.source_file = row.get(0)?;
                        finding.line = row.get::<_, u32>(1)? as usize;
                        break;
                    }
                }
            }
            finding.evidence.cycles.push(siv_ir::verdict::CycleWitness {
                relation: rel.clone(),
                nodes: names.into_iter().map(str::to_owned).collect(),
            });
            break;
        }
    }
    if !witnesses.is_empty() {
        finding
            .message
            .push_str(&format!(" [{}]", witnesses.join("; ")));
    }
    Ok(())
}

/// One row per ordered top-level tuple satisfying the rule's guard.
/// A global rule has no enumerable coverage domain.
pub(crate) struct CoverageDomain {
    pub(crate) ids: Vec<String>,
    tables: Vec<String>,
    conditions: Vec<String>,
}

impl CoverageDomain {
    pub(crate) fn select(&self, columns: &str, filter: Option<String>) -> String {
        let from = if self.tables.is_empty() {
            String::new()
        } else {
            format!(" FROM {}", self.tables.join(" CROSS JOIN "))
        };
        let mut conditions = self.conditions.clone();
        conditions.extend(filter);
        let qualified = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        format!("SELECT {columns}{from}{qualified}")
    }
}

pub(crate) fn coverage_domain(
    conn: &Connection,
    model: &MergedModel,
    rule: &MergedRule,
    schema: &'static str,
    prefix: &'static str,
    deferred: bool,
) -> Result<CoverageDomain> {
    let mut ctx = SqlCtx::new(model, schema, prefix);
    if deferred {
        deferred::register(conn)?;
        ctx.deferred = true;
    }
    let domain = ctx.raw_domain(rule)?;
    ctx.prepare(conn)?;
    Ok(domain)
}

type TupleBindings = (
    CoverageDomain,
    HashMap<String, String>,
    HashMap<String, String>,
);

impl<'a> SqlCtx<'a> {
    fn new(model: &'a MergedModel, schema: &'static str, prefix: &'static str) -> Self {
        Self {
            model,
            schema,
            prefix,
            next_alias: 0,
            reach_tables: BTreeMap::new(),
            cyc_tables: BTreeMap::new(),
            prep: Vec::new(),
            seed_all_depth: 0,
            deferred: false,
        }
    }

    fn prepare(&self, conn: &Connection) -> Result<()> {
        for step in &self.prep {
            match step {
                Prep::Sql(ddl) => conn.execute_batch(ddl)?,
                Prep::CyclicNodes { table, rel } => {
                    materialize_cyclic_nodes(conn, self.schema, table, rel)?;
                }
            }
        }
        Ok(())
    }

    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_alias;
        self.next_alias += 1;
        format!("{}{prefix}_{id}", self.prefix)
    }

    fn domains_of(&mut self, vars: &[(String, String)]) -> TupleBindings {
        let mut columns = HashMap::new();
        let mut types = HashMap::new();
        let mut domain = CoverageDomain {
            ids: Vec::new(),
            tables: Vec::new(),
            conditions: Vec::new(),
        };
        for (var, ty) in vars {
            let alias = self.fresh("m");
            let id = format!("{alias}.entity_id");
            domain
                .tables
                .push(format!("{}{} {alias}", self.schema, members_of(ty)));
            domain
                .conditions
                .push(format!("{alias}.canonical_type = {}", sql_str(ty)));
            domain.ids.push(id.clone());
            columns.insert(var.clone(), id);
            types.insert(var.clone(), ty.clone());
        }
        (domain, columns, types)
    }

    fn raw_domain(&mut self, rule: &MergedRule) -> Result<CoverageDomain> {
        let (mut domain, cols, types) = self.domains_of(&rule.for_vars);
        self.add_when_guard(rule, &mut domain, &cols, &types)?;
        Ok(domain)
    }

    // SQL UNKNOWN may propagate inside a formula, never across a decision
    // boundary (verdict, exception, subject selection or exact tally).
    fn decision(&self, predicate: &str) -> String {
        let fallback = if self.deferred {
            "siv_undecided()"
        } else {
            "0"
        };
        format!("COALESCE(({predicate}), {fallback})")
    }

    fn add_when_guard(
        &mut self,
        rule: &MergedRule,
        domain: &mut CoverageDomain,
        var_cols: &HashMap<String, String>,
        var_types: &HashMap<String, String>,
    ) -> Result<()> {
        if let Some(when) = &rule.when_guard {
            let sql = self.lower_formula(when, var_cols, var_types)?;
            domain
                .conditions
                .push(format!("{} != 0", self.decision(&sql)));
        }
        Ok(())
    }

    fn exception_conditions(
        &mut self,
        rule: &MergedRule,
        var_cols: &HashMap<String, String>,
        var_types: &HashMap<String, String>,
    ) -> Result<Vec<String>> {
        let mut conditions = Vec::with_capacity(rule.exception_indices.len());
        for &idx in &rule.exception_indices {
            let exc = &self.model.exceptions[idx];
            let Some(col) = var_cols.get(&exc.target_var) else {
                conditions.push("0".to_string());
                continue;
            };
            let bc_check = format!(
                "EXISTS (SELECT 1 FROM {}mm_bound_classes bc WHERE bc.bc_id = {} AND bc.entity_id = {col})",
                self.schema,
                sql_str(&exc.bound_class_id)
            );
            if let Some(when) = &exc.when_guard {
                let mut exc_types = var_types.clone();
                if let Some(bc) = self
                    .model
                    .bound_classes
                    .iter()
                    .find(|b| b.id == exc.bound_class_id)
                    && let Some(ty) = bc.targets.first()
                {
                    exc_types.insert(exc.target_var.clone(), ty.clone());
                }
                self.seed_all_depth += 1;
                let guard = self.lower_formula(when, var_cols, &exc_types);
                self.seed_all_depth -= 1;
                // Only evaluate the guard on members of its binding. The guard is typechecked
                // against this binding, and an arithmetic function in it can fail.
                conditions.push(format!(
                    "CASE WHEN {bc_check} THEN ({} != 0) ELSE 0 END",
                    self.decision(&guard?)
                ));
            } else {
                conditions.push(bc_check);
            }
        }
        Ok(conditions)
    }

    /// Ordinary coverage retains the existing counts, including existential witnesses and
    /// subtraction of typed scopes. Comparison coverage uses the ordered raw identity instead.
    fn build_coverage_query(
        &mut self,
        rule: &MergedRule,
    ) -> Result<(CoverageKind, Option<String>)> {
        let mut inner = &rule.formula;
        let mut vars = Vec::new();
        while let CoreFormula::Forall { var, ty, body } = inner {
            // The IR also uses Forall for an assertion inside the rule.
            // Only explicit subjects form the finding and coverage tuple.
            // Keep leading quantified coverage for rules without a `for`.
            if !rule.for_vars.is_empty() && vars.len() == rule.for_vars.len() {
                break;
            }
            vars.push((var.clone(), ty.clone()));
            inner = body.as_ref();
        }

        if vars.is_empty() {
            while let CoreFormula::Exists { var, ty, body } = inner {
                vars.push((var.clone(), ty.clone()));
                inner = body.as_ref();
            }
            if vars.is_empty() {
                return Ok((CoverageKind::Global, None));
            }
            let (mut domain, cols, types) = self.domains_of(&vars);
            let predicate = self.lower_formula(inner, &cols, &types)?;
            domain
                .conditions
                .push(format!("{} != 0", self.decision(&predicate)));
            let kind = if vars.len() == 1 {
                CoverageKind::Witnesses
            } else {
                CoverageKind::WitnessTuples
            };
            return Ok((kind, Some(domain.select("COUNT(*)", None))));
        }

        let (mut domain, cols, types) = self.domains_of(&vars);
        domain.conditions.extend(
            self.exception_conditions(rule, &cols, &types)?
                .into_iter()
                .map(|cond| format!("NOT ({cond})")),
        );
        self.add_when_guard(rule, &mut domain, &cols, &types)?;
        let kind = if vars.len() == 1 {
            CoverageKind::Entities
        } else {
            CoverageKind::Tuples
        };
        Ok((kind, Some(domain.select("COUNT(*)", None))))
    }

    fn build_violation_query(&mut self, rule: &MergedRule) -> Result<String> {
        let mut inner = &rule.formula;
        let mut vars = Vec::new();
        for _ in 0..rule.for_vars.len() {
            let CoreFormula::Forall { var, ty, body } = inner else {
                return Err(RunnerError::Lowering(format!(
                    "rule '{}' declares {} top-level `for` variable(s) but its formula quantifies {}; the violating tuple cannot be reported",
                    rule.name,
                    rule.for_vars.len(),
                    vars.len()
                )));
            };
            vars.push((var.clone(), ty.clone()));
            inner = body.as_ref();
        }
        let (mut domain, cols, types) = self.domains_of(&vars);
        // Materialize one row so the projection and filter use exactly
        // the same values. In particular, a SUM or COUNT occurs only once.
        let measured = global_comparison(rule);
        let mut prefix = String::new();
        let inner_sql = if let Some((op, left, right, expected)) = measured {
            let sl = self.lower_term(left, &cols, &types)?;
            let sr = self.lower_term(right, &cols, &types)?;
            prefix =
                format!("WITH siv_measured(lhs, rhs) AS MATERIALIZED (SELECT ({sl}), ({sr})) ");
            domain.tables.push("siv_measured".into());
            let test = self.comparison_sql(op, (left, "lhs"), (right, "rhs"));
            if expected {
                test
            } else {
                format!("(NOT ({test}))")
            }
        } else {
            self.lower_formula(inner, &cols, &types)?
        };
        let exceptions = self.exception_conditions(rule, &cols, &types)?;
        let mut selected = domain.ids.clone();
        if let Some(first) = domain.ids.first() {
            let alias = self.fresh("e");
            let entities = if previous_base(&vars[0].1).is_some() {
                "mm_previous_entities"
            } else {
                "mm_entities"
            };
            let table = domain.tables.last_mut().expect("one source per variable");
            table.push_str(&format!(
                " LEFT JOIN {}{entities} {alias} ON {alias}.id = {first}",
                self.schema
            ));
            selected.push(format!("COALESCE({alias}.source_file, '')"));
            selected.push(format!("COALESCE({alias}.line, 0)"));
        } else {
            selected.extend([sql_str(GLOBAL_ENTITY_ID), "''".into(), "0".into()]);
        }
        selected.extend(
            exceptions
                .into_iter()
                .map(|condition| format!("({condition})")),
        );
        if measured.is_some() {
            selected.extend(["lhs".to_owned(), "rhs".to_owned()]);
        }
        if let Some(limit) = self
            .model
            .env
            .rules
            .get(&rule.name)
            .and_then(|r| r.baseline_limit.as_ref())
        {
            // Top-level variables are in declaration order. Retrieve the
            // ceiling operand alongside each raw violation, even on freeze.
            let index = rule
                .for_vars
                .iter()
                .position(|(name, _)| name == &limit.variable)
                .ok_or_else(|| {
                    RunnerError::Lowering(format!("missing baseline subject '{}'", limit.variable))
                })?;
            selected.push(format!(
                "(SELECT val_int FROM {}mm_attrs WHERE entity_id = {} AND attr_name = {})",
                self.schema,
                domain.ids[index],
                sql_str(&limit.field)
            ));
        }
        let filter = format!("{} = 0", self.decision(&inner_sql));
        let mut sql = prefix + &domain.select(&selected.join(", "), Some(filter));
        if !domain.ids.is_empty() {
            let ordinals: Vec<_> = (1..=domain.ids.len()).map(|i| i.to_string()).collect();
            sql.push_str(&format!(" ORDER BY {}", ordinals.join(", ")));
        }
        Ok(sql)
    }

    fn existential(&self, domain: &str, predicate: &str) -> String {
        if self.deferred {
            // A single witness decides the result. Without one, IN
            // preserves UNKNOWN if a candidate predicate is undecidable.
            format!("(1 IN (SELECT ({predicate}) FROM {domain}))")
        } else {
            format!("EXISTS (SELECT 1 FROM {domain} AND ({predicate}))")
        }
    }

    /// Quantified names still range over members of the declared type.
    /// Repeated edges cannot change an existential or universal decision.
    fn related_members(&mut self, alias: &str, ty: &str, drv: RelDriver) -> String {
        let schema = self.schema;
        let members = members_of(ty);
        let ra = self.fresh("rd");
        let (bound_side, new_side) = if drv.new_var_is_target {
            ("from_id", "to_id")
        } else {
            ("to_id", "from_id")
        };
        format!(
            "{schema}mm_rels {ra} CROSS JOIN {schema}{members} {alias} \
             ON {alias}.canonical_type = {} AND {alias}.entity_id = {ra}.{new_side} \
             WHERE {ra}.canonical_rel = {} AND {ra}.{bound_side} = {}",
            sql_str(ty),
            sql_str(&drv.rel),
            drv.bound_col
        )
    }

    fn lower_formula(
        &mut self,
        f: &CoreFormula,
        var_cols: &HashMap<String, String>,
        var_types: &HashMap<String, String>,
    ) -> Result<String> {
        let schema = self.schema;
        match f {
            CoreFormula::BoolLit(b) => Ok(if *b { "1=1" } else { "1=0" }.to_string()),
            CoreFormula::Not(inner) => {
                let s = self.lower_formula(inner, var_cols, var_types)?;
                Ok(format!("(NOT ({s}))"))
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
                Ok(format!("((NOT ({sa})) OR ({sb}))"))
            }
            CoreFormula::Exists { var, ty, body } => {
                let members = members_of(ty);
                let alias = self.fresh("ex");
                let mut next_cols = var_cols.clone();
                let mut next_types = var_types.clone();
                next_cols.insert(var.clone(), format!("{alias}.entity_id"));
                next_types.insert(var.clone(), ty.clone());
                // `exists v: T where <bound>.rel(v) and ..`: drive the join from the (indexed)
                // relation tuples of the bound endpoint instead of scanning every member of `T`
                // and probing the relation once per member.
                // For "exists x, y where (a.r(x) and x.s(y))", also look
                // through consecutive existential binders for a required edge
                // to an already bound variable. A small typed subset can be
                // cheaper to scan than an entire neighbourhood.
                let mut predicate = body.as_ref();
                if !self.model.env.subset_parent.contains_key(ty) {
                    while let CoreFormula::Exists { body, .. } = predicate {
                        predicate = body;
                    }
                }
                let mut conjuncts = Vec::new();
                flatten_and(predicate, &mut conjuncts);
                if let Some((pos, drv)) = conjuncts
                    .iter()
                    .enumerate()
                    .find_map(|(i, c)| rel_driver(c, var, var_cols).map(|d| (i, d)))
                {
                    let domain = self.related_members(&alias, ty, drv);
                    if matches!(body.as_ref(), CoreFormula::Exists { .. }) {
                        // Retain the nested predicate in its own scope.
                        let sql = self.lower_formula(body, &next_cols, &next_types)?;
                        return Ok(self.existential(&domain, &sql));
                    }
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
                    // A missing edge makes the conjunction false even if
                    // another term is unknown. Both plans can use the index.
                    return Ok(self.existential(&domain, &rest));
                }
                let bsql = self.lower_formula(body, &next_cols, &next_types)?;
                let domain = format!(
                    "{schema}{members} {alias} WHERE {alias}.canonical_type = {}",
                    sql_str(ty)
                );
                Ok(self.existential(&domain, &bsql))
            }
            CoreFormula::Forall { var, ty, body } => {
                let members = members_of(ty);
                let alias = self.fresh("fa");
                let mut next_cols = var_cols.clone();
                let mut next_types = var_types.clone();
                next_cols.insert(var.clone(), format!("{alias}.entity_id"));
                next_types.insert(var.clone(), ty.clone());
                // Outside the edge domain the implication is already true.
                // Keep the universal counterexample test, including empty domains.
                let (domain, predicate) = if let CoreFormula::Implies(guard, tail) = body.as_ref()
                    && !self.model.env.subset_parent.contains_key(ty)
                    && let Some(drv) = rel_driver(guard, var, var_cols)
                {
                    (self.related_members(&alias, ty, drv), tail)
                } else {
                    (
                        format!(
                            "{schema}{members} {alias} WHERE {alias}.canonical_type = {}",
                            sql_str(ty)
                        ),
                        body,
                    )
                };
                let bsql = self.lower_formula(predicate, &next_cols, &next_types)?;
                if self.deferred {
                    Ok(format!("(0 NOT IN (SELECT ({bsql}) FROM {domain}))"))
                } else {
                    Ok(format!(
                        "NOT EXISTS (SELECT 1 FROM {domain} AND (COALESCE(({bsql}), 0) = 0))"
                    ))
                }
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
                    "EXISTS (SELECT 1 FROM {schema}mm_rels {ra} WHERE {ra}.canonical_rel = {} AND {ra}.from_id = {from_col} AND {ra}.to_id = {to_col})",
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
            CoreFormula::Temporal { var, check } => {
                use siv_ir::ir::TemporalCheck;
                let col = var_cols.get(var).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound temporal variable '{var}'"))
                })?;
                let alias = self.fresh("pair");
                let key = if var_types
                    .get(var)
                    .and_then(|ty| previous_base(ty))
                    .is_some()
                {
                    "previous_id"
                } else {
                    "current_id"
                };
                let changed = if matches!(check, TemporalCheck::Modified) {
                    format!(" AND {alias}.modified = 1")
                } else {
                    String::new()
                };
                Ok(format!(
                    "EXISTS (SELECT 1 FROM {schema}mm_temporal_pairs {alias} WHERE {alias}.{key} = {col}{changed})"
                ))
            }
            CoreFormula::HasPrevious { var, field } => {
                let value = self.lower_term(
                    &CoreTerm::PreviousAttr {
                        var: var.clone(),
                        field: field.clone(),
                    },
                    var_cols,
                    var_types,
                )?;
                Ok(format!("({value} IS NOT NULL)"))
            }
            CoreFormula::Has { var, field } => {
                let col = var_cols.get(var).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound variable '{var}' in has()"))
                })?;
                let col = self.current_key(var_types.get(var), col);
                let aa = self.fresh("h");
                let val_col = self.resolve_attr_sql_col(var_types.get(var), field);
                Ok(format!(
                    "EXISTS (SELECT 1 FROM {schema}mm_attrs {aa} WHERE {aa}.entity_id = {col} AND {aa}.attr_name = {} AND {aa}.{val_col} IS NOT NULL)",
                    sql_str(field)
                ))
            }
            CoreFormula::Cmp { op, left, right } => {
                let sl = self.lower_term(left, var_cols, var_types)?;
                let sr = self.lower_term(right, var_cols, var_types)?;
                // Bound variables name non-null mm_members.entity_id columns.
                // A bare equality lets SQLite use both parts of the member key.
                // Keep the bivalent wrapper for optional attributes and arithmetic.
                if matches!(
                    (op, left, right),
                    (CoreCmpOp::Eq, CoreTerm::Var(_), CoreTerm::Var(_))
                ) {
                    return Ok(format!("({sl} = {sr})"));
                }
                Ok(self.comparison_sql(*op, (left, &sl), (right, &sr)))
            }
        }
    }

    fn comparison_sql(
        &self,
        op: CoreCmpOp,
        (left, sl): (&CoreTerm, &str),
        (right, sr): (&CoreTerm, &str),
    ) -> String {
        let sql_op = match op {
            CoreCmpOp::Eq => "=",
            CoreCmpOp::Ne => "!=",
            CoreCmpOp::Lt => "<",
            CoreCmpOp::Le => "<=",
            CoreCmpOp::Gt => ">",
            CoreCmpOp::Ge => ">=",
            CoreCmpOp::StartsWith | CoreCmpOp::EndsWith | CoreCmpOp::Contains => {
                // Use bytes so embedded NUL survives SQLite text operations.
                // A valid UTF-8 pattern starts and ends at scalar boundaries.
                let hay = format!("CAST(({sl}) AS BLOB)");
                let needle = format!("CAST(({sr}) AS BLOB)");
                let predicate = match op {
                    CoreCmpOp::StartsWith => format!("instr({hay}, {needle}) = 1"),
                    CoreCmpOp::Contains => format!("instr({hay}, {needle}) > 0"),
                    CoreCmpOp::EndsWith => {
                        if matches!(right, CoreTerm::Literal(CoreLit::String(s)) if s.is_empty()) {
                            return format!("(({sl}) IS NOT NULL)");
                        }
                        format!("substr({hay}, -length({needle})) = {needle}")
                    }
                    _ => unreachable!(),
                };
                return format!("COALESCE(({predicate}), 0)");
            }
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
                enum_membership_sql(op, sl, &canon, &variant)
            }
            (CoreCmpOp::Eq | CoreCmpOp::Ne, Some((canon, variant)), None) => {
                enum_membership_sql(op, sr, &canon, &variant)
            }
            _ => format!("(({sl}) {sql_op} ({sr}))"),
        };
        // Strict bivalued semantics: any comparison touching an absent optional field (NULL)
        // evaluates to false (0) rather than propagating SQL NULL into NOT/FORALL.
        if self.deferred && (can_overflow(left) || can_overflow(right)) {
            // Only integer terms can produce the marker. Each operand
            // occurs once, even for filters inside nested aggregates.
            format!("siv_try_cmp('{sql_op}', ({sl}), ({sr}))")
        } else {
            format!("(COALESCE(({raw_cmp}), 0) != 0)")
        }
    }

    fn lower_term(
        &mut self,
        t: &CoreTerm,
        var_cols: &HashMap<String, String>,
        var_types: &HashMap<String, String>,
    ) -> Result<String> {
        let schema = self.schema;
        match t {
            CoreTerm::PreviousAttr { var, field } => {
                let col = var_cols.get(var).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound temporal variable '{var}'"))
                })?;
                let attr = self.fresh("old");
                let value = self.resolve_attr_sql_col(var_types.get(var), field);
                let key = if var_types
                    .get(var)
                    .and_then(|ty| previous_base(ty))
                    .is_some()
                {
                    col.clone()
                } else {
                    let pair = self.fresh("pair");
                    format!(
                        "(SELECT {pair}.previous_id FROM {schema}mm_temporal_pairs {pair} WHERE {pair}.current_id={col})"
                    )
                };
                Ok(format!(
                    "(SELECT {attr}.{value} FROM {schema}mm_previous_attrs {attr} WHERE {attr}.entity_id={key} AND {attr}.attr_name={})",
                    sql_str(field)
                ))
            }
            CoreTerm::Attr { var, field } => {
                let col = var_cols.get(var).ok_or_else(|| {
                    RunnerError::Lowering(format!("unbound variable '{var}' in attr"))
                })?;
                let col = self.current_key(var_types.get(var), col);
                let aa = self.fresh("a");
                // Determine expected column (`val_int`, `val_bool`, `val_text`) from metamodel field type
                let val_col = self.resolve_attr_sql_col(var_types.get(var), field);
                Ok(format!(
                    "(SELECT {aa}.{val_col} FROM {schema}mm_attrs {aa} WHERE {aa}.entity_id = {col} AND {aa}.attr_name = {})",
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
                let func = match (op, self.deferred) {
                    (ArithOp::Add, false) => "siv_add",
                    (ArithOp::Sub, false) => "siv_sub",
                    (ArithOp::Add, true) => "siv_try_add",
                    (ArithOp::Sub, true) => "siv_try_sub",
                };
                Ok(format!("{func}(({sl}), ({sr}))"))
            }
            CoreTerm::Scale { coeff, term } => {
                let st = self.lower_term(term, var_cols, var_types)?;
                let mul = if self.deferred {
                    "siv_try_mul"
                } else {
                    "siv_mul"
                };
                Ok(format!("{mul}({coeff}, ({st}))"))
            }
            CoreTerm::Count { var, ty, filter } => {
                let members = members_of(ty);
                let alias = self.fresh("cnt");
                let mut next_cols = var_cols.clone();
                let mut next_types = var_types.clone();
                next_cols.insert(var.clone(), format!("{alias}.entity_id"));
                next_types.insert(var.clone(), ty.clone());
                if self.deferred
                    && let Some(filter) = filter
                {
                    let predicate = self.lower_formula(filter, &next_cols, &next_types)?;
                    // Without an inner column SQLite can bind the aggregate
                    // to an enclosing query when the filter only uses outer vars.
                    return Ok(format!(
                        "(SELECT siv_try_sum({alias}.entity_id IS NOT NULL, ({predicate})) FROM {schema}{members} {alias} WHERE {alias}.canonical_type = {})",
                        sql_str(ty)
                    ));
                }
                let extra = match filter {
                    Some(f) => {
                        format!(" AND ({})", self.lower_formula(f, &next_cols, &next_types)?)
                    }
                    None => String::new(),
                };
                Ok(format!(
                    "(SELECT COUNT(*) FROM {schema}{members} {alias} WHERE {alias}.canonical_type = {}{extra})",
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
                let members = members_of(ty);
                let alias = self.fresh("agg");
                let mut next_cols = var_cols.clone();
                let mut next_types = var_types.clone();
                next_cols.insert(var.clone(), format!("{alias}.entity_id"));
                next_types.insert(var.clone(), ty.clone());
                let val_sql = self.lower_term(value, &next_cols, &next_types)?;
                // Anchor even a constant or outer-only value to the inner
                // group. Projected member IDs are always non-null.
                let val_sql =
                    format!("CASE WHEN {alias}.entity_id IS NOT NULL THEN ({val_sql}) END");
                if self.deferred {
                    let predicate = match filter {
                        Some(f) => self.lower_formula(f, &next_cols, &next_types)?,
                        None => "1".to_owned(),
                    };
                    let aggregate = match kind {
                        AggKind::Sum => "siv_try_sum",
                        AggKind::Min => "siv_try_min",
                        AggKind::Max => "siv_try_max",
                    };
                    return Ok(format!(
                        "(SELECT {aggregate}(({val_sql}), ({predicate})) FROM {schema}{members} {alias} WHERE {alias}.canonical_type = {})",
                        sql_str(ty)
                    ));
                }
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
                    "(SELECT {fn_name}({val_sql}), 0) FROM {schema}{members} {alias} WHERE {alias}.canonical_type = {}{extra})",
                    sql_str(ty)
                ))
            }
        }
    }

    fn current_key<'key>(
        &mut self,
        ty: Option<&String>,
        col: &'key str,
    ) -> std::borrow::Cow<'key, str> {
        if ty.and_then(|t| previous_base(t)).is_some() {
            let alias = self.fresh("pair");
            format!(
                "(SELECT {alias}.current_id FROM {}mm_temporal_pairs {alias} WHERE {alias}.previous_id={col})",
                self.schema
            ).into()
        } else {
            col.into()
        }
    }

    fn resolve_attr_sql_col(&self, var_ty: Option<&String>, field: &str) -> &'static str {
        if let Some(vt) = var_ty
            && let Some(fields) = self
                .model
                .env
                .entity_fields
                .get(previous_base(vt).unwrap_or(vt))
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
        let table = format!("{}mm_cyc_{}", self.prefix, self.cyc_tables.len());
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
        let schema = self.schema;
        let tbl = format!("{}mm_reach_{idx}", self.prefix);
        let cte_name = format!("{tbl}_cte");
        let rel = sql_str(via);
        let base = match &key.2 {
            Some(ty) => format!(
                "SELECT e.from_id, e.to_id FROM {schema}mm_members s CROSS JOIN {schema}mm_rels e \
                 ON e.canonical_rel = {rel} AND e.from_id = s.entity_id WHERE s.canonical_type = {}",
                sql_str(ty)
            ),
            None => {
                format!("SELECT from_id, to_id FROM {schema}mm_rels WHERE canonical_rel = {rel}")
            }
        };
        // With `avoiding`, pre-filter the step edges (excluding edges out of `avoiding` nodes)
        // into an indexed temp table BEFORE the recursive CTE so SQLite never flips the recursive
        // join order around a correlated `NOT EXISTS` subquery. Without it, the CTE joins the
        // `mm_rels` index directly.
        let (step_ddl, step_tbl, step_filter) = match avoiding {
            Some(av) => {
                let step = format!("{}mm_step_{idx}", self.prefix);
                (
                    format!(
                        "DROP TABLE IF EXISTS temp.{step}; \
                         CREATE TEMP TABLE {step} (from_id TEXT NOT NULL, to_id TEXT NOT NULL, PRIMARY KEY (from_id, to_id)) WITHOUT ROWID; \
                         INSERT OR IGNORE INTO temp.{step} (from_id, to_id) \
                         SELECT from_id, to_id FROM {schema}mm_rels WHERE canonical_rel = {rel} \
                         AND NOT EXISTS (SELECT 1 FROM {schema}mm_members av WHERE av.canonical_type = {} AND av.entity_id = from_id); ",
                        sql_str(av)
                    ),
                    format!("temp.{step}"),
                    String::new(),
                )
            }
            // `mm_rels` holds every relation: restrict the step to this one.
            None => (
                String::new(),
                format!("{schema}mm_rels"),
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

/// A relation atom linking a quantified variable to an already-bound one.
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
    if s.contains('\0') {
        // SQLite accepts NULs in bound text but not in a query string.
        use std::fmt::Write;
        let mut sql = String::from("CAST(X'");
        for byte in s.as_bytes() {
            write!(&mut sql, "{byte:02X}").unwrap();
        }
        sql.push_str("' AS TEXT)");
        return sql;
    }
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The violation SQL the declarative back-end generates for `invariant` over a small metamodel.
    fn violation_sql(invariant: &str) -> String {
        violation_sql_mode(invariant, false)
    }

    #[test]
    fn collecting_global_operands_does_not_duplicate_subqueries() {
        for deferred in [false, true] {
            let sql = violation_sql_mode("assert count(n: N) < sum(n.w for n: N)", deferred);
            assert_eq!(sql.matches("mm_members").count(), 2, "{sql}");
            assert_eq!(sql.matches("mm_attrs").count(), 1, "{sql}");
            assert!(sql.contains("AS MATERIALIZED"), "{sql}");
        }
        assert!(!violation_sql("for n: N assert n.w > 2").contains("siv_measured"));
    }

    fn violation_sql_mode(invariant: &str, deferred: bool) -> String {
        let src = format!(
            "metamodel M {{\n  entity N {{ w: Int }}\n  subset S of N\n  relation N.calls(N)\n}}\n\
             rule m.r on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ {invariant} }}\n}}\n"
        );
        let file = siv_lang::parse_file("t.siv", &src).unwrap();
        let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
        let merged = siv_solver::merge_l0_package(&env, &[file]).unwrap();
        let mut ctx = SqlCtx::new(&merged, "", "");
        ctx.deferred = deferred;
        ctx.build_violation_query(&merged.rules[0]).unwrap()
    }

    #[test]
    fn deferred_comparisons_emit_each_nested_aggregate_once() {
        let sql = violation_sql_mode(
            "assert count(x: N where count(y: N where y.w + 1 > x.w) > 0) > 0",
            true,
        );
        assert_eq!(sql.matches("siv_try_sum(").count(), 2, "{sql}");
        assert_eq!(sql.matches("siv_try_add(").count(), 1, "{sql}");
    }

    #[test]
    fn exists_with_a_relation_atom_on_a_bound_variable_is_driven_from_mm_rels() {
        for inv in [
            "for a: S assert exists b: N where (a.calls(b) and b.w > 1)",
            "for a: S assert exists b: N where (b.w > 1 and a.calls(b))",
            "for a: S assert exists b: N where b.calls(a)",
            "for a: S assert exists b: N where (a.calls(b) and b.w > 1 and b.calls(a))",
        ] {
            let retry = violation_sql_mode(inv, true);
            assert!(
                retry.contains("1 IN (SELECT")
                    && retry.contains("FROM mm_rels rd_")
                    && retry.contains("CROSS JOIN mm_members ex_"),
                "{inv}: {retry}"
            );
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
            "for a: S assert exists b: N where (a.calls(b) or b.w > 1)",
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
    fn only_mandatory_edges_drive_the_new_quantifier_plans() {
        for deferred in [false, true] {
            for (inv, plan) in [
                (
                    "for a: S assert exists b: N, c: N where (a.calls(b) and b.calls(c))",
                    "CROSS JOIN mm_members ex_",
                ),
                (
                    "for a: S assert exists b: N, c: N where (b.calls(a) and c.w > 0)",
                    "CROSS JOIN mm_members ex_",
                ),
                (
                    "for a: S assert forall b: N where (a.calls(b) implies b.w + 1 > 0)",
                    "CROSS JOIN mm_members fa_",
                ),
                (
                    "for a: S assert forall b: N where (b.calls(a) implies b.w > 0)",
                    "CROSS JOIN mm_members fa_",
                ),
            ] {
                let sql = violation_sql_mode(inv, deferred);
                assert!(sql.contains(plan), "{inv}: {sql}");
            }
            for inv in [
                "for a: S assert exists b: N, c: N where (a.calls(b) or c.w > 0)",
                "for a: S assert exists b: N where forall c: N where (a.calls(b) and c.w > 0)",
                "for a: S assert exists b: S, c: N where (a.calls(b) and c.w > 0)",
                "for a: S assert forall b: N where ((a.calls(b) or b.w > 0) implies b.w > 0)",
                "for a: S assert forall b: S where (b.calls(a) implies b.w > 0)",
                "for a: S assert forall b: N where (b.calls(b) implies b.w > 0)",
            ] {
                let sql = violation_sql_mode(inv, deferred);
                assert!(!sql.contains("mm_rels rd_"), "{inv}: {sql}");
            }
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
