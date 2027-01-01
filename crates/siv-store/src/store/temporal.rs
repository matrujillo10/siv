//! A temporal cache entry owns one replaceable payload in the automatic store.
//! Current facts keep their regular representation so ordinary rules and
//! `facts --stats` see only the candidate. Never publish a half-written pair.
use super::*;
use crate::extractor::{EntityPair, TemporalScope};
use rusqlite::Transaction;

type History = (Vec<FactRecord>, BTreeMap<String, EntityPair>);

fn invalid(producer: &str, key: &str) -> StoreError {
    StoreError::FactSchema(format!(
        "invalid temporal cache for producer '{producer}', scope '{key}'. Rebuild automatic facts with siv run --invalidate-cache"
    ))
}

fn checksum(scope: &TemporalScope, history: &[u8]) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(&scope.fingerprint);
    hash.update((history.len() as u64).to_le_bytes());
    hash.update(history);
    // SQLite stores each kind separately, in insertion order. Frame every
    // full record including ID, attributes and its normalized source location.
    for row in scope
        .current
        .iter()
        .filter(|r| matches!(r, FactRecord::Entity { .. }))
        .chain(
            scope
                .current
                .iter()
                .filter(|r| matches!(r, FactRecord::Relation { .. })),
        )
    {
        serde_json::to_writer(&mut hash, row).map_err(|e| StoreError::FactSchema(e.to_string()))?;
        hash.update(b"\n");
    }
    Ok(hex_encode(&hash.finalize()))
}

pub(super) fn save(
    tx: &Transaction<'_>,
    producer: &str,
    version: &str,
    scope: &TemporalScope,
) -> Result<()> {
    let history = serde_json::to_vec(&(&scope.previous, &scope.pairs))
        .map_err(|e| StoreError::FactSchema(e.to_string()))?;
    let digest = checksum(scope, &history)?;
    tx.execute("INSERT OR REPLACE INTO main.temporal_batches
        (extractor_id, extractor_version, scope_key, history, checksum) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![producer,version,scope.scope_key,history,digest])?;
    Ok(())
}

impl FactStore {
    pub(crate) fn replace_temporal(
        &mut self,
        producer: &str,
        version: &str,
        dirty: &[&TemporalScope],
        active: &[String],
    ) -> Result<(usize, usize)> {
        let current = dirty
            .iter()
            .map(|s| {
                (
                    s.scope_key.as_str(),
                    s.fingerprint.as_str(),
                    s.current.as_slice(),
                )
            })
            .collect::<Vec<_>>();
        self.replace_scopes_batch_inner(producer, version, &current, Some(active), dirty)
    }

    pub(crate) fn read_temporal(
        &self,
        producer: &str,
        version: &str,
        key: String,
        fingerprint: String,
    ) -> Result<TemporalScope> {
        let corrupt = || invalid(producer, &key);
        let (history, digest): (Vec<u8>, String) = self
            .conn
            .query_row(
                "SELECT history,checksum FROM main.temporal_batches
             WHERE extractor_id=?1 AND extractor_version=?2 AND scope_key=?3",
                params![producer, version, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| corrupt())?;
        let (previous, pairs): History = serde_json::from_slice(&history).map_err(|_| corrupt())?;
        let mut current = Vec::new();
        let mut entities = self.conn.prepare_cached(
            "SELECT extractor_id,scope_key,id,fact_type,attrs_json,source_file,line FROM main.raw_entities
             WHERE extractor_id=?1 AND scope_key=?2 ORDER BY rowid"
        )?;
        for row in entities.query_map([producer, key.as_str()], |r| {
            Ok(FactRecord::Entity {
                id: r.get(2)?,
                fact_type: r.get(3)?,
                attrs: self.decode_payload(r, "attrs_json")?.0,
                source_file: r.get(5)?,
                line: r.get::<_, i64>(6)? as usize,
            })
        })? {
            current.push(row.map_err(|_| corrupt())?);
        }
        let mut relations = self.conn.prepare_cached(
            "SELECT extractor_id,scope_key,name,from_id,to_json,source_file,line FROM main.raw_relations
             WHERE extractor_id=?1 AND scope_key=?2 ORDER BY rowid"
        )?;
        for row in relations.query_map([producer, key.as_str()], |r| {
            Ok(FactRecord::Relation {
                name: r.get(2)?,
                from: r.get(3)?,
                to: self.decode_payload(r, "to_json")?.0,
                source_file: r.get(5)?,
                line: r.get::<_, i64>(6)? as usize,
            })
        })? {
            current.push(row.map_err(|_| corrupt())?);
        }
        let scope = TemporalScope {
            scope_key: key,
            fingerprint,
            current,
            previous,
            pairs,
        };
        if digest != checksum(&scope, &history)? {
            return Err(invalid(producer, &scope.scope_key));
        }
        Ok(scope)
    }
}
