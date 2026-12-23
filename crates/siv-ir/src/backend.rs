use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Current wire protocol version for `BackendInput` JSON envelopes.
pub const BACKEND_SCHEMA_VERSION: u32 = 1;

fn default_backend_schema_version() -> u32 {
    BACKEND_SCHEMA_VERSION
}

/// Least-privilege Binder-projected input passed over `stdin` JSON to Programmatic (WASM/WASI)
/// and Formal subprocess Back-ends (ADR-005).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackendInput {
    #[serde(default = "default_backend_schema_version")]
    pub schema_version: u32,
    pub rule: String,
    #[serde(default)]
    pub params: BTreeMap<String, serde_json::Value>,
    pub entities: Vec<ProjectedEntity>,
    pub relations: Vec<ProjectedRelation>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectedEntity {
    pub id: String,
    pub types: Vec<String>,
    #[serde(default)]
    pub attrs: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub source_file: String,
    #[serde(default)]
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedRelation {
    pub name: String,
    pub from: String,
    pub to: String,
}

/// One JSONL finding emitted on `stdout` by a Programmatic (WASM) or Formal Back-end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendFindingLine {
    pub entity_id: String,
    pub message: String,
    #[serde(default)]
    pub source_file: String,
    #[serde(default)]
    pub line: usize,
    /// Optional counterexample trace emitted by formal / model-checking Back-ends.
    #[serde(default)]
    pub trace: Vec<String>,
}
