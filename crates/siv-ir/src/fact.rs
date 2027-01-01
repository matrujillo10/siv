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

impl FactRecord {
    fn body_fields(kind: Option<&str>) -> Option<&'static [&'static str]> {
        match kind {
            Some("entity") => Some(&["kind", "id", "type", "attrs", "source_file", "line"]),
            Some("relation") => Some(&["kind", "from", "to", "name", "source_file", "line"]),
            _ => None,
        }
    }

    /// Decode one closed Fact IR body in an enclosing protocol. Standalone
    /// streams retain their optional header and forward-compatible fields.
    /// A value-only intermediate would quietly take the last of two entity IDs.
    /// Keep the shared Fact IR decoder, but close the row shape around the fact.
    pub fn deserialize_body<'de, D: Deserializer<'de>>(
        input: D,
    ) -> std::result::Result<FactRecord, D::Error> {
        use serde::de::{Error, MapAccess, Visitor};
        use serde_json::Value;
        struct Fact;
        impl<'de> Visitor<'de> for Fact {
            type Value = FactRecord;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a Fact IR entity or relation")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<FactRecord, A::Error> {
                let mut fields = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if fields.contains_key(&key) {
                        return Err(A::Error::custom(format!("duplicate fact field {key:?}")));
                    }
                    fields.insert(key, map.next_value()?);
                }
                let tag = fields.get("kind").and_then(Value::as_str);
                let allowed = FactRecord::body_fields(tag)
                    .ok_or_else(|| A::Error::custom("expected a Fact IR entity or relation"))?;
                if let Some(key) = fields.keys().find(|k| !allowed.contains(&k.as_str())) {
                    return Err(A::Error::custom(format!("unknown fact field {key:?}")));
                }
                serde_json::from_value(Value::Object(fields)).map_err(A::Error::custom)
            }
        }
        input.deserialize_map(Fact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_body_fields_match_the_serialized_record_shape() {
        #[derive(Deserialize)]
        struct Body(#[serde(deserialize_with = "FactRecord::deserialize_body")] FactRecord);
        for raw in [
            r#"{"kind":"entity","id":"a","type":"T"}"#,
            r#"{"kind":"relation","name":"link","from":"a","to":"b"}"#,
        ] {
            let record = serde_json::from_str::<Body>(raw).unwrap().0;
            let mut serialized = serde_json::to_value(&record).unwrap();
            let fields = FactRecord::body_fields(serialized["kind"].as_str()).unwrap();
            assert_eq!(serialized.as_object().unwrap().len(), fields.len());
            assert_eq!(
                serde_json::from_value::<Body>(serialized.clone())
                    .unwrap()
                    .0,
                record
            );
            serialized["extension"] = serde_json::Value::Bool(true);
            assert!(serde_json::from_value::<Body>(serialized.clone()).is_err());
            assert_eq!(
                serde_json::from_value::<FactRecord>(serialized).unwrap(),
                record
            );
        }
        assert!(
            serde_json::from_str::<Body>(r#"{"kind":"entity","type":"T","id":"a","id":"b"}"#)
                .is_err()
        );
        assert!(serde_json::from_str::<Body>(r#"{"kind":"header","schema_version":1}"#).is_err());
    }
}
