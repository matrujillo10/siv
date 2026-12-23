//! The extractor's `[extractors.<name>.options]` table (payload v1 `options`).

use crate::paths::normalize_project_dir;
use serde_json::{Map, Value};
use siv_extractor_sdk::ExtractionError;

/// Parsed, validated options. Unknown keys are an error, so a typo never silently changes
/// what is extracted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Project-relative directory the documents' `relative_path`s are relative to, for every
    /// index. `None`: each index's own directory.
    pub source_root: Option<String>,
    /// Emit `ExternalModule` entities and `imports_external` edges (default `true`).
    pub external_imports: bool,
}

impl Options {
    pub fn parse(map: &Map<String, Value>) -> Result<Self, ExtractionError> {
        let bad = |msg: String| ExtractionError::new(format!("invalid options: {msg}"));
        let mut opts = Options {
            source_root: None,
            external_imports: true,
        };
        for (key, value) in map {
            match (key.as_str(), value) {
                ("source_root", Value::String(s)) => {
                    opts.source_root = Some(
                        normalize_project_dir(s).map_err(|e| bad(format!("source_root {e}")))?,
                    );
                }
                ("external_imports", Value::Bool(b)) => opts.external_imports = *b,
                ("source_root", _) => {
                    return Err(bad("source_root must be a string".to_string()));
                }
                ("external_imports", _) => {
                    return Err(bad("external_imports must be a boolean".to_string()));
                }
                (other, _) => {
                    return Err(bad(format!(
                        "unknown option {other:?} (known: source_root, external_imports)"
                    )));
                }
            }
        }
        Ok(opts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<Options, ExtractionError> {
        let Value::Object(m) = serde_json::from_str(json).unwrap() else {
            unreachable!()
        };
        Options::parse(&m)
    }

    #[test]
    fn defaults_and_known_options() {
        let o = parse("{}").unwrap();
        assert_eq!((o.source_root, o.external_imports), (None, true));
        let o = parse(r#"{"source_root":"./svc/","external_imports":false}"#).unwrap();
        assert_eq!(o.source_root.as_deref(), Some("svc"));
        assert!(!o.external_imports);
    }

    #[test]
    fn rejects_unknown_and_mistyped_options() {
        for (json, msg) in [
            (r#"{"source-root":"x"}"#, "unknown option"),
            (r#"{"source_root":1}"#, "must be a string"),
            (r#"{"source_root":"../x"}"#, "must not contain"),
            (r#"{"external_imports":"no"}"#, "must be a boolean"),
        ] {
            let e = parse(json).unwrap_err();
            assert!(e.message.contains(msg), "{json}: {}", e.message);
        }
    }
}
