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
    let mut current = rows.next()?;
    while let Some(first) = current {
        // The queries put each producer's rows together. Borrow each name
        // for lookup and resume its hasher even if other names intervene.
        let producer: String = first.get(0)?;
        let names = groups.entry(producer.clone()).or_default();
        while let Some(row) = current {
            if text(row, 0)? != producer.as_bytes() {
                break;
            }
            let name = std::str::from_utf8(text(row, 2)?)
                .map_err(|error| rusqlite::Error::Utf8Error(2, error))?;
            let hash = match names.get_mut(name) {
                Some(hash) => hash,
                None => names.entry(name.to_owned()).or_default(),
            };
            // Group names are part of the key. The remaining tuple is encoded
            // with fixed field order and a signed 64-bit line number.
            for ix in [1, 3, 4, 5] {
                field(hash, text(row, ix)?);
            }
            hash.update(row.get::<_, i64>(6)?.to_le_bytes());
            current = rows.next()?;
        }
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

#[test]
fn interleaved_groups_resume_their_hash_in_canonical_row_order() {
    let store = FactStore::open_in_memory().unwrap();
    let conn = store.connection();
    conn.execute_batch(
        "INSERT INTO raw_entities VALUES
           ('p','2','d','A','{}','source',4),
           ('p','1','a','A','{}','source',1),
           ('p','1','b','B','{}','source',2),
           ('p','1','c','A','{}','source',3),
           ('q','1','a','A','{}','source',5);
         INSERT INTO raw_relations VALUES
           ('p','1','R','a','[]','source',6),
           ('p','1','R','a','[]','source',6);",
    )
    .unwrap();

    let expected = |rows: &[(&str, &str, &str, i64)]| {
        let mut hash = Sha256::new();
        for &(scope, id, payload, line) in rows {
            for value in [scope, id, payload, "source"] {
                field(&mut hash, value.as_bytes());
            }
            hash.update(line.to_le_bytes());
        }
        hex_encode(&hash.finalize())
    };
    let facts = store.fact_digests().unwrap();
    assert_eq!(
        facts.entities["p"]["A"],
        expected(&[
            ("1", "a", "{}", 1),
            ("1", "c", "{}", 3),
            ("2", "d", "{}", 4)
        ])
    );
    assert_eq!(facts.entities["p"]["B"], expected(&[("1", "b", "{}", 2)]));
    assert_eq!(facts.entities["q"]["A"], expected(&[("1", "a", "{}", 5)]));
    assert_eq!(
        facts.relations["p"]["R"],
        expected(&[("1", "a", "[]", 6); 2])
    );

    // Borrowing the key must not mask corrupt names in a later row.
    conn.execute(
        "UPDATE raw_entities SET fact_type=CAST(x'ff' AS TEXT) WHERE id='d'",
        [],
    )
    .unwrap();
    assert!(matches!(
        store.fact_digests(),
        Err(rusqlite::Error::Utf8Error(2, _))
    ));
}
