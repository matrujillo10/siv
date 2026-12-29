//! SQLite infrastructure for comparing two independent, disposable evaluation stores.

use crate::error::{Result, StoreError};
use crate::fingerprint::hex_encode;
use rusqlite::{Connection, Params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;

/// Count and digest of all identities in a difference, with a bounded preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentitySet {
    pub count: usize,
    /// SHA-256 of the concatenated binary fingerprints in ascending order.
    pub digest: String,
    pub sample: Vec<String>,
}

impl Default for IdentitySet {
    fn default() -> Self {
        Self {
            count: 0,
            digest: format!("sha256:{}", hex_encode(&Sha256::digest([]))),
            sample: Vec::new(),
        }
    }
}

pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn format_identity(identity: &[u8]) -> String {
    format!("sha256:{}", hex_encode(identity))
}

pub fn parse_identity(identity: &str) -> Option<[u8; 32]> {
    let hex = identity.strip_prefix("sha256:")?.as_bytes();
    let mut bytes = [0; 32];
    if hex.len() != bytes.len() * 2 {
        return None;
    }
    for (dst, pair) in bytes.iter_mut().zip(hex.chunks_exact(2)) {
        let digit = |b: u8| char::from(b).to_digit(16).map(|n| n as u8);
        *dst = digit(pair[0])? * 16 + digit(pair[1])?;
    }
    Some(bytes)
}

pub struct ComparisonStore(Connection);

impl ComparisonStore {
    pub fn open(base: &Path, proposed: &Path) -> Result<Self> {
        let connection = Connection::open_in_memory()?;
        for (path, sql) in [
            (base, "ATTACH DATABASE ?1 AS reference"),
            (proposed, "ATTACH DATABASE ?1 AS proposed"),
        ] {
            let filename = path.to_str().ok_or_else(|| StoreError::Io {
                path: path.to_path_buf(),
                source: io::Error::new(io::ErrorKind::InvalidInput, "path is not valid UTF-8"),
            })?;
            connection.execute(sql, [filename])?;
        }
        Ok(Self(connection))
    }

    pub fn connection(&self) -> &Connection {
        &self.0
    }

    /// Summarize a query that returns 32-byte fingerprints. Only the bounded sample leaves SQLite
    /// as allocated identities. SQLite orders the differences and Rust hashes the rows in one pass.
    pub fn summarize(
        &self,
        sql: &str,
        params: impl Params,
        sample_limit: usize,
    ) -> Result<IdentitySet> {
        let mut statement = self
            .0
            .prepare(&format!("SELECT * FROM ({sql}) ORDER BY 1"))?;
        let mut rows = statement.query(params)?;
        let mut count = 0;
        let mut digest = Sha256::new();
        let mut sample = Vec::new();
        while let Some(row) = rows.next()? {
            let value = row.get_ref(0)?;
            let bytes = value.as_blob().map_err(|_| {
                rusqlite::Error::InvalidColumnType(0, "identity".into(), value.data_type())
            })?;
            if bytes.len() != 32 {
                return Err(rusqlite::Error::InvalidQuery.into());
            }
            digest.update(bytes);
            count += 1;
            if sample.len() < sample_limit {
                sample.push(format_identity(bytes));
            }
        }
        Ok(IdentitySet {
            count,
            digest: format_identity(&digest.finalize()),
            sample,
        })
    }
}
