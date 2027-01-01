//! Hash the physical rows the projector will validate. File identity cannot
//! establish this: a producer may emit different facts for the same inputs,
//! and a manual scope need not have an associated file at all.
use super::{BTreeMap, Digest, FactStore, Sha256, hex_encode};
use rusqlite::{Connection, Result, types::ValueRef};

type ByName = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct FactDigests {
    /// Producer package name, then raw entity type or relation name.
    pub entities: ByName,
    pub relations: ByName,
    /// Scope ownership selects which schema validates each physical row,
    /// including an empty manual scope.
    pub manual: String,
}

impl FactStore {
    /// Sorted, length-framed rows retain multiplicity, source locations and
    /// the exact JSON payload. Never decode or normalize an invalid row into
    /// the same value as a valid one. The caller must fall back to ordinary
    /// projection if this optional optimization cannot read an input.
    pub fn fact_digests(&self) -> Result<FactDigests> {
        let mut manual = Sha256::new();
        let mut stmt = self.conn.prepare(
            "SELECT extractor_id, scope_key FROM cache_entries
             WHERE extractor_version = 'manual' ORDER BY 1,2",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            for ix in 0..2 {
                field(&mut manual, text(row, ix)?);
            }
        }
        Ok(FactDigests {
            entities: groups(
                &self.conn,
                "SELECT extractor_id, scope_key, fact_type, id, attrs_json, source_file, line
                 FROM raw_entities ORDER BY extractor_id, scope_key, id",
            )?,
            relations: groups(
                &self.conn,
                "SELECT extractor_id, scope_key, name, from_id, to_json, source_file, line
                 FROM raw_relations ORDER BY 1,2,3,4,5,6,7",
            )?,
            manual: hex_encode(&manual.finalize()),
        })
    }
}

fn field(hash: &mut Sha256, data: &[u8]) {
    hash.update((data.len() as u64).to_le_bytes());
    hash.update(data);
}

fn text<'r>(row: &'r rusqlite::Row<'_>, index: usize) -> Result<&'r [u8]> {
    match row.get_ref(index)? {
        ValueRef::Text(bytes) => Ok(bytes),
        other => Err(rusqlite::Error::InvalidColumnType(
            index,
            "raw fact".into(),
            other.data_type(),
        )),
    }
}

fn groups(conn: &Connection, sql: &str) -> Result<ByName> {
    let mut groups: BTreeMap<String, BTreeMap<String, Sha256>> = BTreeMap::new();
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let hash = groups
            .entry(row.get(0)?)
            .or_default()
            .entry(row.get(2)?)
            .or_default();
        // Group names are part of the key. The remaining tuple is encoded
        // with fixed field order and a signed 64-bit line number.
        for ix in [1, 3, 4, 5] {
            field(hash, text(row, ix)?);
        }
        hash.update(row.get::<_, i64>(6)?.to_le_bytes());
    }
    Ok(groups
        .into_iter()
        .map(|(producer, names)| {
            (
                producer,
                names
                    .into_iter()
                    .map(|(name, hash)| (name, hex_encode(&hash.finalize())))
                    .collect(),
            )
        })
        .collect())
}
