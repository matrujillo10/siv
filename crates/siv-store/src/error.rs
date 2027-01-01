use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error(
        "extractor '{extractor}' has an invalid pass_env[{index}] in siv/runtime.toml. Provide a variable name only, without '=' or control characters"
    )]
    InvalidPassEnv { extractor: String, index: usize },
    #[error("{0}")]
    FactSchema(String),
    #[error("cannot migrate legacy manual facts: {0}")]
    ManualMigration(String),
    #[error("extractor '{extractor}' emitted an invalid entity or relation endpoint ID {id:?}")]
    InvalidId { extractor: String, id: String },
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error(
        "incompatible Fact Store {location} (schema v{found}, this siv supports v{supported}): {reason}"
    )]
    IncompatibleSchema {
        location: String,
        found: i32,
        supported: i32,
        reason: String,
    },

    #[error("I/O error at '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "{}target '{target}' resolves to '{resolved}', outside project root '{project_root}'; \
         refusing to read outside the project root or silently treat the target as empty",
        match .extractor {
            Some(name) => format!("extractor '{name}' "),
            None => "extractor ".to_string(),
        }
    )]
    TargetEscapesProject {
        extractor: Option<String>,
        target: PathBuf,
        resolved: PathBuf,
        project_root: PathBuf,
    },

    #[error(
        "{}target '{target}' is not accessible: {reason}",
        match .extractor {
            Some(name) => format!("extractor '{name}' "),
            None => "extractor ".to_string(),
        }
    )]
    TargetInaccessible {
        extractor: Option<String>,
        target: PathBuf,
        reason: String,
    },

    #[error(
        "extractor '{extractor}' has overlapping directory targets '{target_a}' and '{target_b}'; \
         each directory target is an independent scope, so remove the nested/duplicate target (keep only the enclosing target if files belong in one scope)"
    )]
    OverlappingTargets {
        extractor: String,
        target_a: String,
        target_b: String,
    },

    #[error("invalid Fact IR JSONL at line {line}: {message}")]
    InvalidJsonl { line: usize, message: String },

    #[error("unsupported Fact IR schema_version {found} at line {line} (supported: {supported})")]
    UnsupportedSchemaVersion {
        line: usize,
        found: u32,
        supported: u32,
    },

    #[error("extractor '{extractor}' failed (exit {exit_code:?}): {stderr}")]
    ExtractorFailed {
        extractor: String,
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("extractor '{extractor}' timed out after {timeout_ms}ms")]
    ExtractorTimeout { extractor: String, timeout_ms: u64 },

    #[error(
        "extractor '{extractor}' emitted fact for '{source_file}' that does not match any active dirty scope"
    )]
    UnattributableFact {
        extractor: String,
        source_file: String,
    },

    #[error(
        "entity ID collision in extractor '{extractor}': entity '{id}' emitted by both scope '{scope_a}' and scope '{scope_b}' with different payloads ({detail})"
    )]
    EntityIdCollision {
        extractor: String,
        id: String,
        scope_a: String,
        scope_b: String,
        detail: Box<str>,
    },

    #[error(
        "duplicate entity ID in extractor '{extractor}': entity '{id}' duplicated within scope '{scope}' with different payloads ({first_loc} vs {second_loc}, {detail})"
    )]
    DuplicateEntityInScope {
        extractor: String,
        id: Box<str>,
        scope: String,
        first_loc: Box<str>,
        second_loc: Box<str>,
        detail: Box<str>,
    },

    #[error(
        "extractor '{extractor}' required target '{target}' matched 0 files with file_patterns {patterns:?} (relative to the {base}). Check the patterns or set optional = true on this target if an empty selection is intentional"
    )]
    EmptyTarget {
        extractor: String,
        target: String,
        patterns: Vec<String>,
        base: &'static str,
    },

    #[error("invalid `file_patterns` glob '{pattern}': {reason}")]
    InvalidFilePattern { pattern: String, reason: String },

    #[error(
        "extractor '{extractor}' wrote more than {limit_bytes} bytes to stdout (limit exceeded; process group killed). \
         An extractor must emit Fact IR incrementally-sized JSONL; split the work across scopes or targets"
    )]
    ExtractorOutputLimit {
        extractor: String,
        limit_bytes: usize,
    },

    #[error("extractor '{extractor}' could not be launched: {detail}")]
    ExtractorLaunch { extractor: String, detail: String },

    #[error("extractor '{extractor}' has no configured command")]
    MissingExtractorCommand { extractor: String },

    #[error(
        "extractor '{extractor}' has reserved package.version 'manual' (used by `siv ingest`); choose another version"
    )]
    ReservedExtractorVersion { extractor: String },

    #[error(
        "manual/automatic scope collision for extractor '{extractor}' on scope '{scope}': \
         a manual `siv ingest` entry and an automatic extractor entry cannot share the exact same \
         (extractor_id, scope_key) because `raw_entities` and `raw_relations` are keyed by \
         (extractor_id, scope_key). Refusing to overwrite or prune data; use a distinct `--scope` \
         for `siv ingest`. Back up conflicting legacy stores before recovery."
    )]
    ManualScopeCollision { extractor: String, scope: String },
}
