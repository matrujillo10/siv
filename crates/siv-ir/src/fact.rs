use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

/// Current wire protocol version for `Fact IR` JSONL streams.
pub const FACT_IR_SCHEMA_VERSION: u32 = 1;

/// Minimal `Fact IR` (JSONL) wire envelope spoken between external Extractors / `siv ingest`
/// and `siv` Core's SQLite Fact Store (ADR-004).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FactRecord {
    /// Optional stream header announcing the Fact IR protocol version.
    Header { schema_version: u32 },
    Entity {
        id: String,
        #[serde(rename = "type")]
        fact_type: String,
        #[serde(default)]
        attrs: BTreeMap<String, serde_json::Value>,
        #[serde(default)]
        source_file: String,
        #[serde(default)]
        line: usize,
    },
    Relation {
        name: String,
        from: String,
        #[serde(deserialize_with = "deserialize_one_or_many")]
        to: Vec<String>,
        #[serde(default)]
        source_file: String,
        #[serde(default)]
        line: usize,
    },
}

fn deserialize_one_or_many<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    match OneOrMany::deserialize(deserializer)? {
        OneOrMany::One(s) => Ok(vec![s]),
        OneOrMany::Many(v) => Ok(v),
    }
}
