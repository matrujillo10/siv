//! Staging for the two independently validated and projected snapshots.
use crate::{Result, RunnerError};
use rusqlite::Connection;
use siv_ir::ir::previous_type;
use siv_store::FactStore;

/// Keep the paired projection local to this run. A failed or superseded
/// assembly must not leave matching data from an earlier candidate.
pub(crate) fn clear_pairs(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP TABLE IF EXISTS temp.mm_temporal_pairs;
        DROP TABLE IF EXISTS temp.mm_previous_members;
        DROP TABLE IF EXISTS temp.mm_previous_entities;
        DROP TABLE IF EXISTS temp.mm_previous_attrs;",
    )?;
    Ok(())
}

/// Link explicit (current ID, previous ID, semantic change) triples. No
/// current or previous row may be paired more than once. Callers must
/// validate raw records against the producer schema before projection.
pub fn link_previous_projection<'a>(
    current: &mut FactStore,
    previous: &FactStore,
    pairs: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
) -> Result<()> {
    let db = current.connection_mut();
    clear_pairs(db)?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TEMP TABLE mm_temporal_pairs(
        current_id TEXT PRIMARY KEY, previous_id TEXT NOT NULL UNIQUE,
        modified INTEGER NOT NULL CHECK (modified IN (0,1))
    ) WITHOUT ROWID;
    CREATE TEMP TABLE mm_previous_members(
        canonical_type TEXT NOT NULL, entity_id TEXT NOT NULL,
        PRIMARY KEY(canonical_type,entity_id)
    ) WITHOUT ROWID;
    CREATE TEMP TABLE mm_previous_entities(
        id TEXT PRIMARY KEY, source_file TEXT NOT NULL, line INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE TEMP TABLE mm_previous_attrs(
        entity_id TEXT NOT NULL, attr_name TEXT NOT NULL,
        val_text TEXT, val_int INTEGER, val_bool INTEGER,
        PRIMARY KEY (entity_id,attr_name)
    ) WITHOUT ROWID;",
    )?;
    {
        let mut entity = tx.prepare("SELECT 1 FROM mm_entities WHERE id=?1")?;
        let mut old = previous
            .connection()
            .prepare("SELECT 1 FROM mm_entities WHERE id=?1")?;
        let mut insert =
            tx.prepare("INSERT OR IGNORE INTO temp.mm_temporal_pairs VALUES(?1,?2,?3)")?;
        for (current_id, previous_id, modified) in pairs {
            let issue = if !entity.exists([current_id])? {
                Some("missing current entity")
            } else if !old.exists([previous_id])? {
                Some("missing previous entity")
            } else if insert.execute((current_id, previous_id, modified))? != 1 {
                Some("duplicate correspondence")
            } else {
                None
            };
            if let Some(issue) = issue {
                return Err(RunnerError::DataQuality(format!(
                    "temporal pair '{current_id}' → '{previous_id}': {issue}"
                )));
            }
        }
    }
    // Copy only validated projection rows, including prior entities without
    // a candidate. Persist no comparison data beyond the current connection.
    let old = previous.connection();
    {
        let mut read = old.prepare("SELECT id,source_file,line FROM mm_entities")?;
        let mut write = tx.prepare("INSERT INTO temp.mm_previous_entities VALUES(?1,?2,?3)")?;
        let mut rows = read.query([])?;
        while let Some(r) = rows.next()? {
            write.execute((r.get_ref(0)?, r.get_ref(1)?, r.get_ref(2)?))?;
        }
    }
    {
        let mut read = old.prepare("SELECT canonical_type, entity_id FROM mm_members")?;
        let mut write = tx.prepare("INSERT INTO temp.mm_previous_members VALUES(?1,?2)")?;
        let mut rows = read.query([])?;
        while let Some(r) = rows.next()? {
            let ty = r
                .get_ref(0)?
                .as_str()
                .map_err(|e| RunnerError::DataQuality(e.to_string()))?;
            write.execute((previous_type(ty), r.get_ref(1)?))?;
        }
    }
    {
        let mut read =
            old.prepare("SELECT entity_id,attr_name,val_text,val_int,val_bool FROM mm_attrs")?;
        let mut write = tx.prepare("INSERT INTO temp.mm_previous_attrs VALUES(?1,?2,?3,?4,?5)")?;
        let mut rows = read.query([])?;
        while let Some(r) = rows.next()? {
            write.execute((
                r.get_ref(0)?,
                r.get_ref(1)?,
                r.get_ref(2)?,
                r.get_ref(3)?,
                r.get_ref(4)?,
            ))?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn require_previous_projection(db: &Connection, rule: &str) -> Result<()> {
    let ready:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE type='table' AND name='mm_temporal_pairs')",
        [], |r|r.get(0))?;
    if !ready {
        return Err(RunnerError::DataQuality(format!(
            "temporal rule '{rule}' requires a validated previous projection"
        )));
    }
    Ok(())
}
