//! `siv-extract-sql`: replays SQL DDL/migration files into the final schema and emits it as
//! Fact IR (`sql.Table`, `sql.Column`, `sql.Index`, `sql.ForeignKey`, `sql.Policy`).
//! See the README for the model, the ID scheme and the blind spots.

mod emit;
mod model;
mod names;
mod replay;
#[cfg(test)]
mod replay_tests;

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use names::SqlDialect;
use replay::Replayer;
use serde_json::{Map, Value};
use siv_extractor_sdk::{CacheScope, Emitter, ExtractionError, Payload};
use std::cmp::Ordering;

/// The extractor's options (`[extractors.<name>.options]` in `siv/runtime.toml`).
#[derive(Debug, Clone)]
pub struct Options {
    pub dialect: SqlDialect,
    pub default_schema: String,
    pub file_order: FileOrder,
    exclude: GlobSet,
}

/// How the files of one target are ordered before replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOrder {
    /// The order the host lists them: byte-wise on the project-relative path.
    Listed,
    /// Digit runs compare as numbers (`V2__x.sql` before `V10__x.sql`).
    Natural,
}

const OPTION_KEYS: [&str; 4] = ["dialect", "default_schema", "file_order", "exclude"];

fn bad_option(msg: String) -> ExtractionError {
    ExtractionError::new(format!("invalid payload: options.{msg}"))
}

impl Options {
    pub fn parse(options: &Map<String, Value>) -> Result<Self, ExtractionError> {
        if let Some(k) = options.keys().find(|k| !OPTION_KEYS.contains(&k.as_str())) {
            return Err(bad_option(format!(
                "{k} is not an option of siv-extract-sql (known: {})",
                OPTION_KEYS.join(", ")
            )));
        }
        let string = |key: &str| -> Result<Option<&str>, ExtractionError> {
            match options.get(key) {
                None => Ok(None),
                Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.as_str())),
                Some(other) => Err(bad_option(format!(
                    "{key} must be a non-empty string, got {other}"
                ))),
            }
        };
        let dialect = match string("dialect")? {
            None => SqlDialect::Postgres,
            Some(d) => SqlDialect::parse(d).ok_or_else(|| {
                bad_option(format!(
                    "dialect {d:?} is unknown (expected one of {})",
                    SqlDialect::ALL.join(", ")
                ))
            })?,
        };
        let file_order = match string("file_order")? {
            None | Some("listed") => FileOrder::Listed,
            Some("natural") => FileOrder::Natural,
            Some(o) => {
                return Err(bad_option(format!(
                    "file_order {o:?} is unknown (expected listed or natural)"
                )));
            }
        };
        let mut exclude_builder = GlobSetBuilder::new();
        match options.get("exclude") {
            None => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let Value::String(s) = item else {
                        return Err(bad_option(
                            "exclude must contain only non-empty strings".to_string(),
                        ));
                    };
                    if s.is_empty() {
                        return Err(bad_option(
                            "exclude must contain only non-empty strings".to_string(),
                        ));
                    }
                    exclude_builder.add(compile_glob(s)?);
                }
            }
            Some(other) => {
                return Err(bad_option(format!(
                    "exclude must be an array of strings, got {other}"
                )));
            }
        }
        let exclude = exclude_builder
            .build()
            .map_err(|e| bad_option(format!("cannot compile exclude globs ({e})")))?;
        Ok(Options {
            dialect,
            default_schema: string("default_schema")?
                .unwrap_or(dialect.default_schema())
                .to_string(),
            file_order,
            exclude,
        })
    }

    pub fn excludes(&self, rel_path: &str) -> bool {
        self.exclude.is_match(rel_path)
    }
}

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
            bad_option(format!(
                "exclude pattern {pattern:?} is not a valid glob ({e})"
            ))
        })
}

/// Natural order: runs of ASCII digits compare by numeric value, everything else bytewise.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let dx = a.iter().take_while(|c| c.is_ascii_digit()).count();
                let dy = b.iter().take_while(|c| c.is_ascii_digit()).count();
                let (nx, ny) = (trim_zeros(&a[..dx]), trim_zeros(&b[..dy]));
                let ord = nx.len().cmp(&ny.len()).then_with(|| nx.cmp(ny));
                if ord != Ordering::Equal {
                    return ord;
                }
                // Same value: fewer leading zeros first, so the order stays total.
                let ord = dx.cmp(&dy);
                if ord != Ordering::Equal {
                    return ord;
                }
                (a, b) = (&a[dx..], &b[dy..]);
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(y);
                }
                (a, b) = (&a[1..], &b[1..]);
            }
        }
    }
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|c| **c == b'0').count();
    &d[n.min(d.len().saturating_sub(1))..]
}

/// The handler passed to `siv_extractor_sdk::run`.
pub fn extract(payload: &Payload, out: &mut Emitter) -> Result<(), ExtractionError> {
    let opts = Options::parse(&payload.options)?;
    if payload.cache_scope != CacheScope::PerTarget {
        return Err(ExtractionError::new(
            "invalid payload: siv-extract-sql replays whole migration directories and needs \
             cache_scope = \"per_target\"",
        ));
    }
    // Table ID -> the target that defines it: two migration directories describing the same
    // `schema.table` would emit one ID twice with different locations.
    let mut owners: std::collections::BTreeMap<String, &str> = std::collections::BTreeMap::new();
    for target in &payload.targets {
        let mut files: Vec<(String, &std::path::Path)> = target
            .files
            .iter()
            .map(|f| payload.rel_path(f).map(|r| (r, f.as_path())))
            .collect::<Result<_, _>>()?;
        files.retain(|(rel, _)| !opts.excludes(rel));
        if opts.file_order == FileOrder::Natural {
            files.sort_by(|a, b| natural_cmp(&a.0, &b.0));
        }
        let mut replay = Replayer::new(opts.dialect, &opts.default_schema);
        for (rel, abs) in files {
            let bytes = std::fs::read(abs).map_err(|e| {
                ExtractionError::at(rel.clone(), None, format!("cannot read file: {e}"))
            })?;
            let text = String::from_utf8(bytes)
                .map_err(|_| ExtractionError::at(rel.clone(), None, "file is not valid UTF-8"))?;
            replay.replay_file(&rel, &text)?;
        }
        for t in replay.schema.tables.values() {
            let id = emit::table_id(t);
            if let Some(first) = owners.insert(id.clone(), &target.scope_key) {
                return Err(ExtractionError::new(format!(
                    "table {id} is defined by two targets ({first:?} and {:?}); a table ID \
                     must belong to one migration directory, so give each database its own \
                     schema names",
                    target.scope_key
                )));
            }
        }
        emit::emit_schema(&replay.schema, out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_compares_numbers() {
        let mut v = vec!["V10__a.sql", "V2__a.sql", "V1__a.sql", "V2__b.sql"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["V1__a.sql", "V2__a.sql", "V2__b.sql", "V10__a.sql"]);
        assert_eq!(natural_cmp("a01", "a1"), Ordering::Greater);
        assert_eq!(natural_cmp("a1", "a1"), Ordering::Equal);
        assert_eq!(natural_cmp("a", "a1"), Ordering::Less);
    }

    #[test]
    fn options_are_validated() {
        let parse = |s: &str| {
            Options::parse(
                serde_json::from_str::<Value>(s)
                    .unwrap()
                    .as_object()
                    .unwrap(),
            )
        };
        assert_eq!(parse("{}").unwrap().dialect, SqlDialect::Postgres);
        assert_eq!(parse("{}").unwrap().default_schema, "public");
        assert_eq!(
            parse(r#"{"dialect":"sqlite"}"#).unwrap().default_schema,
            "main"
        );
        assert!(
            parse(r#"{"dialect":"oracle"}"#)
                .unwrap_err()
                .message
                .contains("unknown")
        );
        assert!(
            parse(r#"{"dialet":"mysql"}"#)
                .unwrap_err()
                .message
                .contains("not an option")
        );
        assert!(parse(r#"{"dialect":1}"#).is_err());
        assert!(parse(r#"{"file_order":"x"}"#).is_err());
        assert!(parse(r#"{"exclude":"U*.sql"}"#).is_err());
        assert!(parse(r#"{"exclude":[1]}"#).is_err());
        assert!(parse(r#"{"exclude":[""]}"#).is_err());
        assert!(parse(r#"{"exclude":["[a"]}"#).is_err());
        assert!(parse(r#"{"exclude":["[]"]}"#).is_err());
        assert!(parse(r#"{"exclude":["[z-a]"]}"#).is_err());
        assert!(parse(r#"{"exclude":["{a,b"]}"#).is_err());
        assert!(parse(r#"{"exclude":["a}"]}"#).is_err());
        assert!(parse(r#"{"exclude":["a\\"]}"#).is_err());
    }

    #[test]
    fn exclude_globs_match_project_relative_paths() {
        let o = Options::parse(
            serde_json::json!({
                "exclude": [
                    "U*.sql",
                    "db/seed/**",
                    "db/down/*.sql",
                    "./local.sql",
                    "**/*.{undo,seed}.sql",
                    "R[0-9]__*.sql",
                    "_[!V]*.sql"
                ]
            })
            .as_object()
            .unwrap(),
        )
        .unwrap();
        assert!(o.excludes("U1__undo.sql"));
        assert!(o.excludes("db/migrations/U12__drop.sql"));
        assert!(!o.excludes("db/migrations/V1__init.sql"));
        assert!(o.excludes("db/seed/001.sql"));
        assert!(o.excludes("db/seed/nested/002.sql"));
        assert!(!o.excludes("other/db/seed/001.sql"));
        assert!(o.excludes("db/down/001.sql"));
        assert!(!o.excludes("db/down/sub/001.sql"));
        assert!(o.excludes("local.sql"));
        assert!(o.excludes("db/local.sql"));
        assert!(o.excludes("001.undo.sql"));
        assert!(o.excludes("db/001.seed.sql"));
        assert!(o.excludes("db/R1__repeat.sql"));
        assert!(!o.excludes("db/Ra__repeat.sql"));
        assert!(o.excludes("db/_x.sql"));
        assert!(!o.excludes("db/_V.sql"));
    }
}
