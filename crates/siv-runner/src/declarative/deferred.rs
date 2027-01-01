//! Recovery after checked arithmetic aborted a violation query. A BLOB is
//! outside the domain of every typed integer term. Use it for overflow so
//! SQL NULL can still represent a missing optional attribute. Comparisons
//! turn the marker into SQL UNKNOWN, which AND, OR, NOT and IN propagate.
use super::{IntOverflow, checked_operand};
use rusqlite::functions::{Aggregate, Context, FunctionFlags};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, Result};

fn overflow() -> Value {
    Value::Blob(Vec::new())
}

fn absent(ctx: &Context<'_>, i: usize) -> bool {
    matches!(ctx.get_raw(i), ValueRef::Null)
}

fn pending(ctx: &Context<'_>, i: usize) -> bool {
    matches!(ctx.get_raw(i), ValueRef::Blob(_))
}

fn binary(ctx: &Context<'_>, op: fn(i64, i64) -> Option<i64>) -> Result<Value> {
    // A missing operand makes the arithmetic term absent, even if the
    // other operand overflowed. Neither input order can change that.
    if absent(ctx, 0) || absent(ctx, 1) {
        return Ok(Value::Null);
    }
    if pending(ctx, 0) || pending(ctx, 1) {
        return Ok(overflow());
    }
    match (checked_operand(ctx, 0)?, checked_operand(ctx, 1)?) {
        (Some(a), Some(b)) => Ok(op(a, b).map_or_else(overflow, Value::Integer)),
        _ => Ok(Value::Null),
    }
}

fn compare(ctx: &mut Context<'_>) -> Result<Option<bool>> {
    if absent(ctx, 1) || absent(ctx, 2) {
        return Ok(Some(false));
    }
    if pending(ctx, 1) || pending(ctx, 2) {
        return Ok(None);
    }
    let (Some(a), Some(b)) = (checked_operand(ctx, 1)?, checked_operand(ctx, 2)?) else {
        return Ok(Some(false));
    };
    Ok(Some(
        match ctx
            .get_raw(0)
            .as_str()
            .map_err(|_| rusqlite::Error::InvalidQuery)?
        {
            "=" => a == b,
            "!=" => a != b,
            "<" => a < b,
            "<=" => a <= b,
            ">" => a > b,
            ">=" => a >= b,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
    ))
}

#[derive(Clone, Copy)]
enum Fold {
    Sum,
    Min,
    Max,
}

#[derive(Default)]
struct Accumulator {
    total: Option<i128>,
    unknown: bool,
}

impl Aggregate<Accumulator, Value> for Fold {
    fn init(&self, _: &mut Context<'_>) -> Result<Accumulator> {
        Ok(Accumulator::default())
    }

    fn step(&self, ctx: &mut Context<'_>, acc: &mut Accumulator) -> Result<()> {
        // An absent value contributes nothing, even with an unknown filter.
        if absent(ctx, 0) {
            return Ok(());
        }
        match ctx.get::<Option<bool>>(1)? {
            Some(false) => return Ok(()),
            None => acc.unknown = true,
            Some(true) if pending(ctx, 0) => acc.unknown = true,
            Some(true) => {
                if let Some(n) = checked_operand(ctx, 0)? {
                    let n = i128::from(n);
                    acc.total = Some(match (self, acc.total) {
                        (_, None) => n,
                        (Self::Sum, Some(t)) => t + n,
                        (Self::Min, Some(t)) => t.min(n),
                        (Self::Max, Some(t)) => t.max(n),
                    });
                }
            }
        }
        Ok(())
    }

    fn finalize(&self, _: &mut Context<'_>, acc: Option<Accumulator>) -> Result<Value> {
        let acc = acc.unwrap_or_default();
        Ok(if acc.unknown {
            overflow()
        } else {
            i64::try_from(acc.total.unwrap_or_default()).map_or_else(|_| overflow(), Value::Integer)
        })
    }
}

pub(super) fn register(conn: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("siv_try_add", 2, flags, |c| binary(c, i64::checked_add))?;
    conn.create_scalar_function("siv_try_sub", 2, flags, |c| binary(c, i64::checked_sub))?;
    conn.create_scalar_function("siv_try_mul", 2, flags, |c| binary(c, i64::checked_mul))?;
    conn.create_scalar_function("siv_try_cmp", 3, flags, compare)?;
    conn.create_scalar_function("siv_undecided", 0, flags, |_| -> Result<bool> {
        Err(rusqlite::Error::UserFunctionError(
            IntOverflow("undecided predicate".into()).into(),
        ))
    })?;
    conn.create_aggregate_function("siv_try_sum", 2, flags, Fold::Sum)?;
    conn.create_aggregate_function("siv_try_min", 2, flags, Fold::Min)?;
    conn.create_aggregate_function("siv_try_max", 2, flags, Fold::Max)?;
    Ok(())
}
