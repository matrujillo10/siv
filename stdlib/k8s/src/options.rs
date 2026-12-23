//! `[extractors.k8s.options]` of the consumer's `siv/runtime.toml`.
//!
//! | option | type | default | meaning |
//! |---|---|---|---|
//! | `default_namespace` | string | `"default"` | namespace of an object without `metadata.namespace` |
//! | `cluster_scoped_kinds` | array of strings | `[]` | extra kinds to treat as cluster-scoped (a CRD in the same target already declares its own scope) |
//! | `exclude` | array of globs | `[]` | project-relative paths the extractor must not read (Helm `templates/`, kustomize patches) |
//!
//! An unknown option, or one of the wrong type, is an error: a typo must never silently fall
//! back to the default.

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use serde_json::{Map, Value};
use siv_extractor_sdk::ExtractionError;
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub struct Options {
    pub default_namespace: String,
    pub cluster_scoped_kinds: BTreeSet<String>,
    exclude: GlobSet,
}

fn bad(msg: impl std::fmt::Display) -> ExtractionError {
    ExtractionError::new(format!("invalid option: {msg}"))
}

fn string_list(v: &Value, name: &str) -> Result<Vec<String>, ExtractionError> {
    let Value::Array(items) = v else {
        return Err(bad(format!("`{name}` must be an array of strings")));
    };
    items
        .iter()
        .map(|i| match i {
            Value::String(s) if !s.is_empty() => Ok(s.clone()),
            _ => Err(bad(format!("`{name}` must contain only non-empty strings"))),
        })
        .collect()
}

/// Same glob semantics as the manifest's `file_patterns` (ADR-012): `/` separator, `*` never
/// crosses it, `**` crosses directories, a pattern without `/` matches the file name at any
/// depth, a leading `./` is ignored.
fn compile_glob(pattern: &str) -> Result<Glob, ExtractionError> {
    let p = pattern.strip_prefix("./").unwrap_or(pattern);
    let p = if p.contains('/') {
        p.to_string()
    } else {
        format!("**/{p}")
    };
    GlobBuilder::new(&p)
        .literal_separator(true)
        .build()
        .map_err(|e| {
            bad(format!(
                "`exclude` pattern {pattern:?} is not a valid glob ({e})"
            ))
        })
}

pub(crate) fn is_valid_namespace(s: &str) -> bool {
    !s.is_empty() && !s.contains('/') && !s.chars().any(char::is_whitespace) && !s.starts_with('_')
}

impl Options {
    pub fn from_map(map: &Map<String, Value>) -> Result<Options, ExtractionError> {
        let mut default_namespace = "default".to_string();
        let mut cluster = BTreeSet::new();
        let mut exclude = GlobSetBuilder::new();
        for (k, v) in map {
            match k.as_str() {
                "default_namespace" => {
                    let Value::String(s) = v else {
                        return Err(bad("`default_namespace` must be a string"));
                    };
                    if !is_valid_namespace(s) {
                        return Err(bad(format!(
                            "`default_namespace` {s:?} is not a valid namespace name"
                        )));
                    }
                    default_namespace = s.clone();
                }
                "cluster_scoped_kinds" => cluster.extend(string_list(v, k)?),
                "exclude" => {
                    for p in string_list(v, k)? {
                        exclude.add(compile_glob(&p)?);
                    }
                }
                other => {
                    return Err(bad(format!(
                        "unknown option `{other}` (known: default_namespace, cluster_scoped_kinds, exclude)"
                    )));
                }
            }
        }
        Ok(Options {
            default_namespace,
            cluster_scoped_kinds: cluster,
            exclude: exclude
                .build()
                .map_err(|e| bad(format!("cannot compile `exclude` ({e})")))?,
        })
    }

    pub fn excludes(&self, rel_path: &str) -> bool {
        self.exclude.is_match(rel_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opts(v: Value) -> Result<Options, ExtractionError> {
        let Value::Object(m) = v else { panic!() };
        Options::from_map(&m)
    }

    #[test]
    fn defaults_and_values() {
        let o = opts(json!({})).unwrap();
        assert_eq!(o.default_namespace, "default");
        assert!(o.cluster_scoped_kinds.is_empty() && !o.excludes("a.yaml"));
        let o = opts(json!({"default_namespace":"prod","cluster_scoped_kinds":["Gateway"],"exclude":["charts/**/templates/**","kustomization.yaml"]})).unwrap();
        assert_eq!(o.default_namespace, "prod");
        assert!(o.cluster_scoped_kinds.contains("Gateway"));
        assert!(o.excludes("charts/app/templates/deploy.yaml"));
        assert!(
            o.excludes("k8s/overlays/kustomization.yaml"),
            "no `/`: any depth"
        );
        assert!(!o.excludes("charts/app/values.yaml"));
    }

    #[test]
    fn invalid_options_are_errors() {
        for v in [
            json!({"default_namespace": 1}),
            json!({"default_namespace": ""}),
            json!({"default_namespace": "a/b"}),
            json!({"default_namespace": "_cluster"}),
            json!({"cluster_scoped_kinds": "Node"}),
            json!({"exclude": [1]}),
            json!({"exclude": ["[a"]}),
            json!({"defualt_namespace": "x"}),
        ] {
            let e = opts(v.clone()).unwrap_err();
            assert!(
                e.message.starts_with("invalid option:"),
                "{v}: {}",
                e.message
            );
        }
    }
}
