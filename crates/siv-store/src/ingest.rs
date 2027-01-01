use crate::error::{Result, StoreError};
use crate::fingerprint::hex_encode;
use crate::store::FactStore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use siv_ir::fact::{FACT_IR_SCHEMA_VERSION, FactRecord};
use std::io::BufRead;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestStats {
    pub extractor_id: String,
    pub scope_key: String,
    pub entities: usize,
    pub relations: usize,
}

pub fn parse_jsonl<R: BufRead>(reader: R) -> Result<(Vec<FactRecord>, String)> {
    let mut records = Vec::new();
    let mut hasher = Sha256::new();
    for (idx, line_res) in reader.lines().enumerate() {
        let line = line_res.map_err(|source| StoreError::Io {
            path: std::path::PathBuf::from("<ingest>"),
            source,
        })?;
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let rec: FactRecord =
            serde_json::from_str(trimmed).map_err(|e| StoreError::InvalidJsonl {
                line: idx + 1,
                message: e.to_string(),
            })?;
        if let FactRecord::Header { schema_version } = rec {
            if schema_version != FACT_IR_SCHEMA_VERSION {
                return Err(StoreError::UnsupportedSchemaVersion {
                    line: idx + 1,
                    found: schema_version,
                    supported: FACT_IR_SCHEMA_VERSION,
                });
            }
            continue;
        }
        records.push(rec);
    }
    let digest = hex_encode(&hasher.finalize());
    Ok((records, digest))
}

pub fn ingest_jsonl<R: BufRead>(
    store: &mut FactStore,
    reader: R,
    extractor_id: &str,
    scope_key: &str,
) -> Result<IngestStats> {
    write_ingest(store, reader, extractor_id, scope_key, None)
}

/// Validate the full stream before replacing a durable scope. The untyped
/// store primitive remains available to low-level projection and migration tests.
pub fn ingest_checked<R: BufRead>(
    store: &mut FactStore,
    reader: R,
    extractor_id: &str,
    scope_key: &str,
    schema: &crate::ExtractorSchema,
) -> Result<IngestStats> {
    write_ingest(store, reader, extractor_id, scope_key, Some(schema))
}

fn write_ingest<R: BufRead>(
    store: &mut FactStore,
    reader: R,
    extractor_id: &str,
    scope_key: &str,
    schema: Option<&crate::ExtractorSchema>,
) -> Result<IngestStats> {
    let (records, hash) = parse_jsonl(reader)?;
    if let Some(schema) = schema {
        for record in &records {
            schema.check_record(extractor_id, record)?;
        }
    }
    let (entities, relations) =
        store.replace_scope_facts(extractor_id, "manual", scope_key, &hash, &records)?;
    Ok(IngestStats {
        extractor_id: extractor_id.to_string(),
        scope_key: scope_key.to_string(),
        entities,
        relations,
    })
}
