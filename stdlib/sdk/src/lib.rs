//! Rust SDK for `siv-stdlib` extractors.
//!
//! It mirrors the Python SDK (`sdk/python/siv_extractor.py`). [`Payload`] reads the host's
//! stdin request, payload v1 (ADR-012 amendment 5). [`Emitter`] validates and collects
//! `Fact IR` records. [`run`] ties them together and fails closed: on any error nothing is
//! written to stdout, one `error: <file>:<line>: <message>` line goes to stderr, and the exit
//! code is 1.
//!
//! An extractor reads only the files the payload lists ([`Payload::files`] or each
//! [`Target::files`]) and never walks a target's `path` itself. A file it reads without the
//! host listing it changes facts without changing the cache key.

use serde_json::{Map, Value};
use siv_ir::fact::{FACT_IR_SCHEMA_VERSION, FactRecord};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

/// Input the extractor cannot handle: a malformed payload, a file it cannot parse, or an
/// invalid fact. `file` is project-relative where known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionError {
    pub file: Option<String>,
    pub line: Option<usize>,
    pub message: String,
}

impl ExtractionError {
    /// An error without a location.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            file: None,
            line: None,
            message: message.into(),
        }
    }

    /// An error in `file` (project-relative), optionally at a 1-based `line`.
    pub fn at(file: impl Into<String>, line: Option<usize>, message: impl Into<String>) -> Self {
        Self {
            file: Some(file.into()),
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for ExtractionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.file, self.line) {
            (Some(file), Some(line)) => write!(f, "error: {file}:{line}: {}", self.message),
            (Some(file), None) => write!(f, "error: {file}: {}", self.message),
            (None, Some(line)) => write!(f, "error: line {line}: {}", self.message),
            (None, None) => write!(f, "error: {}", self.message),
        }
    }
}

impl std::error::Error for ExtractionError {}

/// The manifest's `cache_scope`, as the host reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheScope {
    PerFile,
    PerTarget,
}

/// One scope to (re-)extract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub scope_key: String,
    pub path: PathBuf,
    /// Sorted absolute paths of exactly the files of this scope.
    pub files: Vec<PathBuf>,
}

/// The validated stdin request, payload v1.
#[derive(Debug, Clone, PartialEq)]
pub struct Payload {
    pub project_root: PathBuf,
    pub cache_scope: CacheScope,
    /// `[extractors.<name>.options]` from the consumer's `siv/runtime.toml` (`{}` if none).
    pub options: Map<String, Value>,
    pub targets: Vec<Target>,
}

fn payload_error(message: impl fmt::Display) -> ExtractionError {
    ExtractionError::new(format!("invalid payload: {message}"))
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn need<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    at: &str,
) -> Result<&'a Value, ExtractionError> {
    obj.get(key)
        .ok_or_else(|| payload_error(format!("missing required field {at}{key}")))
}

fn need_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    at: &str,
) -> Result<&'a str, ExtractionError> {
    match need(obj, key, at)? {
        Value::String(s) => Ok(s),
        other => Err(payload_error(format!(
            "{at}{key} must be a string, got {}",
            type_name(other)
        ))),
    }
}

fn need_abs(value: &str, name: &str) -> Result<PathBuf, ExtractionError> {
    let path = PathBuf::from(value);
    if value.is_empty() || !path.is_absolute() {
        return Err(payload_error(format!(
            "{name} must be an absolute path, got {value:?}"
        )));
    }
    Ok(path)
}

impl Payload {
    /// Parses and validates one payload document. Unknown fields are ignored so that a newer
    /// host stays compatible; every field payload v1 defines is required and type-checked.
    pub fn parse(text: &str) -> Result<Self, ExtractionError> {
        if text.trim().is_empty() {
            return Err(payload_error("stdin is empty (expected one JSON object)"));
        }
        let doc: Value = serde_json::from_str(text)
            .map_err(|e| payload_error(format!("not valid JSON ({e})")))?;
        let Value::Object(doc) = doc else {
            return Err(payload_error(format!(
                "expected a JSON object, got {}",
                type_name(&doc)
            )));
        };
        let project_root = need_abs(need_str(&doc, "project_root", "")?, "project_root")?;
        let cache_scope = match need_str(&doc, "cache_scope", "")? {
            "per_file" => CacheScope::PerFile,
            "per_target" => CacheScope::PerTarget,
            other => {
                return Err(payload_error(format!(
                    "cache_scope must be one of [\"per_file\", \"per_target\"], got {other:?}"
                )));
            }
        };
        let options = match need(&doc, "options", "")? {
            Value::Object(m) => m.clone(),
            other => {
                return Err(payload_error(format!(
                    "options must be an object, got {}",
                    type_name(other)
                )));
            }
        };
        let Value::Array(raw_targets) = need(&doc, "targets", "")? else {
            return Err(payload_error(format!(
                "targets must be an array, got {}",
                type_name(&doc["targets"])
            )));
        };
        let mut targets = Vec::with_capacity(raw_targets.len());
        for (i, t) in raw_targets.iter().enumerate() {
            let at = format!("targets[{i}].");
            let Value::Object(t) = t else {
                return Err(payload_error(format!(
                    "targets[{i}] must be an object, got {}",
                    type_name(t)
                )));
            };
            let scope_key = need_str(t, "scope_key", &at)?.to_string();
            let path = need_abs(need_str(t, "path", &at)?, &format!("{at}path"))?;
            let Value::Array(raw_files) = need(t, "files", &at)? else {
                return Err(payload_error(format!(
                    "{at}files must be an array of strings, got {}",
                    type_name(&t["files"])
                )));
            };
            let mut files = Vec::with_capacity(raw_files.len());
            for (j, f) in raw_files.iter().enumerate() {
                let Value::String(f) = f else {
                    return Err(payload_error(format!(
                        "{at}files[{j}] must be a string, got {}",
                        type_name(f)
                    )));
                };
                files.push(need_abs(f, &format!("{at}files[{j}]"))?);
            }
            targets.push(Target {
                scope_key,
                path,
                files,
            });
        }
        Ok(Payload {
            project_root,
            cache_scope,
            options,
            targets,
        })
    }

    /// Reads one payload document from `reader` (normally stdin).
    pub fn read_from(mut reader: impl Read) -> Result<Self, ExtractionError> {
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|e| payload_error(format!("cannot read stdin ({e})")))?;
        let text = String::from_utf8(bytes)
            .map_err(|e| payload_error(format!("stdin is not valid UTF-8 ({e})")))?;
        Self::parse(&text)
    }

    /// The sorted, de-duplicated union of every target's files.
    pub fn files(&self) -> Vec<&Path> {
        let mut all: Vec<&Path> = self
            .targets
            .iter()
            .flat_map(|t| t.files.iter().map(PathBuf::as_path))
            .collect();
        all.sort();
        all.dedup();
        all
    }

    /// The `/`-separated path of `abs` relative to `project_root`, as facts' `source_file`
    /// must spell it. A path outside the project root is an error.
    pub fn rel_path(&self, abs: &Path) -> Result<String, ExtractionError> {
        let rel = abs.strip_prefix(&self.project_root).map_err(|_| {
            ExtractionError::new(format!(
                "{} is outside project_root {}",
                abs.display(),
                self.project_root.display()
            ))
        })?;
        let mut parts = Vec::new();
        for c in rel.components() {
            match c {
                Component::Normal(s) => parts.push(s.to_str().ok_or_else(|| {
                    ExtractionError::new(format!("{} is not valid UTF-8", abs.display()))
                })?),
                Component::CurDir => {}
                _ => {
                    return Err(ExtractionError::new(format!(
                        "{} does not name a file inside project_root",
                        abs.display()
                    )));
                }
            }
        }
        if parts.is_empty() {
            return Err(ExtractionError::new(format!(
                "{} does not name a file inside project_root",
                abs.display()
            )));
        }
        Ok(parts.join("/"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RelationKey {
    name: String,
    from: String,
    to: Vec<String>,
    source_file: String,
    line: usize,
}

#[derive(Debug, Clone)]
struct EntitySemantics {
    fact_type: String,
    attrs: BTreeMap<String, Value>,
    first_scope: Option<String>,
}

/// Collects validated `Fact IR` records and writes them deterministically.
#[derive(Debug, Default)]
pub struct Emitter {
    /// Keyed by `(scope_key, entity_id)` (`None` for unscoped [`Emitter::entity`] calls) so
    /// distinct scopes in one batch may each emit a shared entity ID with identical `(type, attrs)`
    /// and their own authentic `(source_file, line)`.
    entities: BTreeMap<(Option<String>, String), FactRecord>,
    /// Semantic identity index `entity_id -> EntitySemantics` enforcing cross-scope
    /// type/attribute consistency (matching `FactStore`'s `EntityIdCollision` rule).
    semantic: BTreeMap<String, EntitySemantics>,
    relations: BTreeSet<RelationKey>,
}

/// Scope-bound view over [`Emitter`] for multi-target extractors (e.g. `cache_scope = "per_target"`).
///
/// Within one scope, duplicate entity IDs must match on type, attributes, and location (matching
/// [`Emitter::entity`]). Across distinct scopes in the same batch, sharing an entity ID with
/// identical `(type, attrs)` preserves each scope's authentic `(source_file, line)` so the host
/// can attribute, cache, and prune each scope independently, while differing `(type, attrs)` still
/// fails closed as a semantic conflict.
/// L2 fixtures have one expected record per entity ID across the entire fixture.
/// Give each shared ID one owner when certifying such inputs (ADR-007, ADR-012).
pub struct ScopedEmitter<'a> {
    inner: &'a mut Emitter,
    scope_key: String,
}

fn check_source_file(source_file: &str, line: usize) -> Result<(), ExtractionError> {
    let bad = source_file.is_empty()
        || source_file.starts_with('/')
        || source_file.contains('\\')
        || source_file
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..");
    if bad {
        return Err(ExtractionError {
            file: None,
            line: (line > 0).then_some(line),
            message: format!(
                "source_file {source_file:?} must be a normalized `/`-separated path inside \
                 project_root (use Payload::rel_path)"
            ),
        });
    }
    Ok(())
}

fn check_line(source_file: &str, line: usize) -> Result<(), ExtractionError> {
    if line == 0 {
        return Err(ExtractionError::at(
            source_file,
            None,
            "line must be >= 1 (Fact IR lines are 1-based)",
        ));
    }
    Ok(())
}

fn non_empty(
    value: &str,
    what: &str,
    source_file: &str,
    line: usize,
) -> Result<(), ExtractionError> {
    if value.is_empty() {
        return Err(ExtractionError::at(
            source_file,
            Some(line),
            format!("{what} must not be empty"),
        ));
    }
    Ok(())
}

impl Emitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a scope-bound emitter for `scope_key` (typically `target.scope_key`).
    ///
    /// Entities emitted through distinct scopes may share an `id` when their `fact_type` and
    /// `attrs` are identical, keeping each scope's authentic `(source_file, line)`; differing
    /// `fact_type` or `attrs` fails closed with an error naming both scopes.
    pub fn scope(&mut self, scope_key: impl Into<String>) -> ScopedEmitter<'_> {
        ScopedEmitter {
            inner: self,
            scope_key: scope_key.into(),
        }
    }

    fn record_entity(
        &mut self,
        scope: Option<&str>,
        id: impl Into<String>,
        fact_type: impl Into<String>,
        attrs: BTreeMap<String, Value>,
        source_file: &str,
        line: usize,
    ) -> Result<(), ExtractionError> {
        let (id, fact_type) = (id.into(), fact_type.into());
        check_source_file(source_file, line)?;
        check_line(source_file, line)?;
        non_empty(&id, "entity.id", source_file, line)?;
        non_empty(&fact_type, "entity.type", source_file, line)?;
        let record = FactRecord::Entity {
            id: id.clone(),
            fact_type: fact_type.clone(),
            attrs: attrs.clone(),
            source_file: source_file.to_string(),
            line,
        };
        let key = (scope.map(str::to_string), id.clone());
        if let Some(existing) = self.entities.get(&key) {
            if *existing == record {
                return Ok(());
            }
            return Err(ExtractionError::at(
                source_file,
                Some(line),
                match scope {
                    Some(sk) => format!(
                        "entity '{id}' emitted twice in scope '{sk}' with different payloads"
                    ),
                    None => format!("entity '{id}' emitted twice with different payloads"),
                },
            ));
        }
        if let Some(prev) = self.semantic.get(&id) {
            if prev.fact_type != fact_type || prev.attrs != attrs {
                return Err(ExtractionError::at(
                    source_file,
                    Some(line),
                    match (prev.first_scope.as_deref(), scope) {
                        (Some(a), Some(b)) => format!(
                            "entity '{id}' has conflicting type or attributes between scope '{a}' and scope '{b}'"
                        ),
                        _ => format!("entity '{id}' emitted twice with different payloads"),
                    },
                ));
            }
        } else {
            self.semantic.insert(
                id,
                EntitySemantics {
                    fact_type,
                    attrs,
                    first_scope: scope.map(str::to_string),
                },
            );
        }
        self.entities.insert(key, record);
        Ok(())
    }

    /// Records one entity. Emitting the same `id` again with an identical record is a no-op;
    /// with a different type, attributes or location it is an error (the host would reject
    /// the stream as a duplicate entity).
    pub fn entity(
        &mut self,
        id: impl Into<String>,
        fact_type: impl Into<String>,
        attrs: BTreeMap<String, Value>,
        source_file: &str,
        line: usize,
    ) -> Result<(), ExtractionError> {
        self.record_entity(None, id, fact_type, attrs, source_file, line)
    }

    /// Records one relation from `from` to every id in `to` (one unary edge per destination).
    pub fn relation(
        &mut self,
        name: impl Into<String>,
        from: impl Into<String>,
        to: Vec<String>,
        source_file: &str,
        line: usize,
    ) -> Result<(), ExtractionError> {
        let (name, from) = (name.into(), from.into());
        check_source_file(source_file, line)?;
        check_line(source_file, line)?;
        non_empty(&name, "relation.name", source_file, line)?;
        non_empty(&from, "relation.from", source_file, line)?;
        if to.is_empty() {
            return Err(ExtractionError::at(
                source_file,
                Some(line),
                "relation.to must not be empty",
            ));
        }
        for t in &to {
            non_empty(t, "relation.to[]", source_file, line)?;
        }
        self.relations.insert(RelationKey {
            name,
            from,
            to,
            source_file: source_file.to_string(),
            line,
        });
        Ok(())
    }

    /// Number of entities recorded so far.
    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }

    /// Number of relation records recorded so far (after de-duplication).
    pub fn relation_count(&self) -> usize {
        self.relations.len()
    }

    /// Writes the header and every record: entities sorted by `(id, source_file, line)`, then
    /// relations sorted and de-duplicated, so identical input always yields identical bytes
    /// regardless of target order.
    pub fn write_to(self, mut out: impl Write) -> io::Result<()> {
        serde_json::to_writer(
            &mut out,
            &FactRecord::Header {
                schema_version: FACT_IR_SCHEMA_VERSION,
            },
        )?;
        out.write_all(b"\n")?;
        let mut entities: Vec<FactRecord> = self.entities.into_values().collect();
        entities.sort_by(|a, b| match (a, b) {
            (
                FactRecord::Entity {
                    id: id_a,
                    source_file: sf_a,
                    line: line_a,
                    ..
                },
                FactRecord::Entity {
                    id: id_b,
                    source_file: sf_b,
                    line: line_b,
                    ..
                },
            ) => (id_a, sf_a, line_a).cmp(&(id_b, sf_b, line_b)),
            _ => std::cmp::Ordering::Equal,
        });
        for record in entities {
            serde_json::to_writer(&mut out, &record)?;
            out.write_all(b"\n")?;
        }
        for rel in self.relations {
            let record = FactRecord::Relation {
                name: rel.name,
                from: rel.from,
                to: rel.to,
                source_file: rel.source_file,
                line: rel.line,
            };
            serde_json::to_writer(&mut out, &record)?;
            out.write_all(b"\n")?;
        }
        out.flush()
    }
}

impl ScopedEmitter<'_> {
    /// Records one entity owned by this scope; see [`Emitter::scope`].
    pub fn entity(
        &mut self,
        id: impl Into<String>,
        fact_type: impl Into<String>,
        attrs: BTreeMap<String, Value>,
        source_file: &str,
        line: usize,
    ) -> Result<(), ExtractionError> {
        self.inner.record_entity(
            Some(&self.scope_key),
            id,
            fact_type,
            attrs,
            source_file,
            line,
        )
    }

    /// Records one relation owned by this scope.
    pub fn relation(
        &mut self,
        name: impl Into<String>,
        from: impl Into<String>,
        to: Vec<String>,
        source_file: &str,
        line: usize,
    ) -> Result<(), ExtractionError> {
        self.inner.relation(name, from, to, source_file, line)
    }
}

/// Runs an extractor over explicit streams; see [`run`].
pub fn run_with<F>(input: impl Read, out: impl Write, mut err: impl Write, handler: F) -> i32
where
    F: FnOnce(&Payload, &mut Emitter) -> Result<(), ExtractionError>,
{
    let result = Payload::read_from(input).and_then(|payload| {
        let mut emitter = Emitter::new();
        handler(&payload, &mut emitter)?;
        Ok(emitter)
    });
    match result {
        Ok(emitter) => {
            // Buffer first so a failing write cannot leave partial facts on stdout.
            let mut buf = Vec::new();
            if let Err(e) = emitter.write_to(&mut buf) {
                let _ = writeln!(err, "error: cannot serialize facts ({e})");
                return 1;
            }
            let mut out = out;
            match out.write_all(&buf).and_then(|()| out.flush()) {
                Ok(()) => 0,
                Err(e) => {
                    let _ = writeln!(err, "error: cannot write facts to stdout ({e})");
                    1
                }
            }
        }
        Err(e) => {
            let _ = writeln!(err, "{e}");
            1
        }
    }
}

/// Reads the payload from stdin, calls `handler` once, and on success writes the facts to
/// stdout and returns 0. On any error it writes nothing to stdout, prints one error line to
/// stderr and returns 1. Use as `std::process::exit(siv_extractor_sdk::run(extract))`.
pub fn run<F>(handler: F) -> i32
where
    F: FnOnce(&Payload, &mut Emitter) -> Result<(), ExtractionError>,
{
    run_with(
        io::stdin().lock(),
        io::stdout().lock(),
        io::stderr().lock(),
        handler,
    )
}

/// Like [`run`] for an extractor binary that answers `--version`: when the command line is
/// exactly `--version` or `-V` it prints `<name> <version>` on stdout and returns 0 without
/// touching stdin (`siv doctor` uses it to report the installed extractor). Anything else is
/// [`run`]. Use as
/// `std::process::exit(siv_extractor_sdk::run_named("siv-extract-x", env!("CARGO_PKG_VERSION"), extract))`.
pub fn run_named<F>(name: &str, version: &str, handler: F) -> i32
where
    F: FnOnce(&Payload, &mut Emitter) -> Result<(), ExtractionError>,
{
    if is_version_request(std::env::args_os().skip(1)) {
        println!("{name} {version}");
        return 0;
    }
    run(handler)
}

fn is_version_request(mut args: impl Iterator<Item = std::ffi::OsString>) -> bool {
    matches!(
        (args.next(), args.next()),
        (Some(a), None) if a == "--version" || a == "-V"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAYLOAD: &str = r#"{"project_root":"/p","cache_scope":"per_target","options":{"k":1},
        "targets":[{"scope_key":"db","path":"/p/db","files":["/p/db/b.sql","/p/db/a.sql"]},
                   {"scope_key":"x","path":"/p/x","files":["/p/db/a.sql"]}]}"#;

    fn run_str(
        input: &str,
        handler: impl FnOnce(&Payload, &mut Emitter) -> Result<(), ExtractionError>,
    ) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_with(input.as_bytes(), &mut out, &mut err, handler);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn only_a_lone_version_flag_is_a_version_request() {
        let req = |a: &[&str]| is_version_request(a.iter().map(std::ffi::OsString::from));
        assert!(req(&["--version"]));
        assert!(req(&["-V"]));
        assert!(!req(&[]));
        assert!(!req(&["--version", "x"]));
        assert!(!req(&["--versions"]));
    }

    #[test]
    fn parses_payload_v1_and_unions_files() {
        let p = Payload::parse(PAYLOAD).unwrap();
        assert_eq!(p.cache_scope, CacheScope::PerTarget);
        assert_eq!(p.options["k"], 1);
        assert_eq!(
            p.files(),
            vec![Path::new("/p/db/a.sql"), Path::new("/p/db/b.sql")]
        );
        assert_eq!(p.rel_path(Path::new("/p/db/a.sql")).unwrap(), "db/a.sql");
        assert!(p.rel_path(Path::new("/q/a.sql")).is_err());
        assert!(p.rel_path(Path::new("/p")).is_err());
    }

    #[test]
    fn rejects_malformed_payloads() {
        for (input, msg) in [
            ("", "stdin is empty"),
            ("[]", "expected a JSON object"),
            (
                r#"{"cache_scope":"per_file","options":{},"targets":[]}"#,
                "missing required field project_root",
            ),
            (
                r#"{"project_root":"rel","cache_scope":"per_file","options":{},"targets":[]}"#,
                "absolute path",
            ),
            (
                r#"{"project_root":"/p","cache_scope":"repo","options":{},"targets":[]}"#,
                "cache_scope must be one of",
            ),
            (
                r#"{"project_root":"/p","cache_scope":"per_file","options":[],"targets":[]}"#,
                "options must be an object",
            ),
            (
                r#"{"project_root":"/p","cache_scope":"per_file","options":{},"targets":[{"scope_key":"a","path":"/p/a"}]}"#,
                "missing required field targets[0].files",
            ),
            (
                r#"{"project_root":"/p","cache_scope":"per_file","options":{},"targets":[{"scope_key":"a","path":"/p/a","files":[1]}]}"#,
                "targets[0].files[0] must be a string",
            ),
        ] {
            let err = Payload::parse(input).unwrap_err();
            assert!(err.message.contains(msg), "{input}: {}", err.message);
        }
    }

    #[test]
    fn success_writes_header_and_sorted_deduplicated_facts() {
        let (code, out, err) = run_str(PAYLOAD, |_, e| {
            e.relation("r", "b", vec!["a".into()], "db/a.sql", 2)?;
            e.entity("b", "T", BTreeMap::new(), "db/a.sql", 1)?;
            e.entity("a", "T", BTreeMap::new(), "db/a.sql", 1)?;
            e.entity("a", "T", BTreeMap::new(), "db/a.sql", 1)?;
            e.relation("r", "b", vec!["a".into()], "db/a.sql", 2)
        });
        assert_eq!((code, err.as_str()), (0, ""));
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], r#"{"kind":"header","schema_version":1}"#);
        assert!(lines[1].contains(r#""id":"a""#) && lines[2].contains(r#""id":"b""#));
        assert_eq!(lines.len(), 4, "{out}");
    }

    #[test]
    fn any_error_writes_nothing_to_stdout() {
        let (code, out, err) = run_str(PAYLOAD, |_, e| {
            e.entity("a", "T", BTreeMap::new(), "db/a.sql", 1)?;
            Err(ExtractionError::at(
                "db/a.sql",
                Some(7),
                "unsupported syntax",
            ))
        });
        assert_eq!((code, out.as_str()), (1, ""));
        assert_eq!(err, "error: db/a.sql:7: unsupported syntax\n");

        let (code, out, err) = run_str(PAYLOAD, |_, e| {
            e.entity("a", "T", BTreeMap::new(), "db/a.sql", 1)?;
            e.entity("a", "U", BTreeMap::new(), "db/a.sql", 1)
        });
        assert_eq!((code, out.as_str()), (1, ""));
        assert!(
            err.contains("emitted twice with different payloads"),
            "{err}"
        );

        let (code, _, err) = run_str("{", |_, _| Ok(()));
        assert_eq!(code, 1);
        assert!(
            err.starts_with("error: invalid payload: not valid JSON"),
            "{err}"
        );
    }

    #[test]
    fn invalid_facts_are_rejected() {
        let mut e = Emitter::new();
        for sf in ["", "/abs", "a/../b", "./a", "a\\b", "a//b"] {
            assert!(e.entity("x", "T", BTreeMap::new(), sf, 1).is_err(), "{sf}");
        }
        assert!(e.entity("x", "T", BTreeMap::new(), "a", 0).is_err());
        assert!(e.entity("", "T", BTreeMap::new(), "a", 1).is_err());
        assert!(e.entity("x", "", BTreeMap::new(), "a", 1).is_err());
        assert!(e.relation("r", "x", vec!["y".into()], "a", 0).is_err());
        assert!(e.relation("r", "x", vec![], "a", 1).is_err());
        assert!(e.relation("r", "x", vec![String::new()], "a", 1).is_err());
        assert!(e.relation("", "x", vec!["y".into()], "a", 1).is_err());
    }

    #[test]
    fn relation_count_reflects_deduplication_and_streams_byte_exact_output() {
        let mut e = Emitter::new();
        e.entity("b", "T", BTreeMap::new(), "db/a.sql", 1).unwrap();
        e.entity("a", "T", BTreeMap::new(), "db/a.sql", 1).unwrap();
        e.relation("r2", "a", vec!["b".into()], "db/a.sql", 3)
            .unwrap();
        e.relation("r1", "b", vec!["a".into()], "db/a.sql", 2)
            .unwrap();
        e.relation("r1", "b", vec!["a".into()], "db/a.sql", 2)
            .unwrap();
        e.relation("r1", "a", vec!["b".into()], "db/a.sql", 4)
            .unwrap();
        assert_eq!(e.entity_count(), 2);
        assert_eq!(e.relation_count(), 3);

        let mut buf = Vec::new();
        e.write_to(&mut buf).unwrap();
        let expected = concat!(
            r#"{"kind":"header","schema_version":1}"#,
            "\n",
            r#"{"kind":"entity","id":"a","type":"T","attrs":{},"source_file":"db/a.sql","line":1}"#,
            "\n",
            r#"{"kind":"entity","id":"b","type":"T","attrs":{},"source_file":"db/a.sql","line":1}"#,
            "\n",
            r#"{"kind":"relation","name":"r1","from":"a","to":["b"],"source_file":"db/a.sql","line":4}"#,
            "\n",
            r#"{"kind":"relation","name":"r1","from":"b","to":["a"],"source_file":"db/a.sql","line":2}"#,
            "\n",
            r#"{"kind":"relation","name":"r2","from":"a","to":["b"],"source_file":"db/a.sql","line":3}"#,
            "\n",
        );
        assert_eq!(String::from_utf8(buf).unwrap(), expected);
    }

    #[test]
    fn scoped_emitter_preserves_per_scope_provenance_and_rejects_semantic_or_intra_scope_conflicts()
    {
        let mut attrs = BTreeMap::new();
        attrs.insert("name".into(), serde_json::json!("typing"));
        attrs.insert("package".into(), serde_json::json!("python-stdlib"));

        // 1. Distinct scopes emitting the same entity ID with identical (type, attrs) and
        //    authentic distinct locations emit both records deterministically regardless of order.
        let emit_both = |first_shop: bool| -> String {
            let mut e = Emitter::new();
            let scopes: [(&str, &str, usize); 2] = if first_shop {
                [
                    ("services/shop", "services/shop/main.py", 2),
                    ("services/billing", "services/billing/app.py", 5),
                ]
            } else {
                [
                    ("services/billing", "services/billing/app.py", 5),
                    ("services/shop", "services/shop/main.py", 2),
                ]
            };
            for (sk, sf, line) in scopes {
                let mut sc = e.scope(sk);
                sc.entity(
                    "external:python:python-stdlib:typing",
                    "code.ExternalModule",
                    attrs.clone(),
                    sf,
                    line,
                )
                .unwrap();
            }
            assert_eq!(e.entity_count(), 2);
            let mut buf = Vec::new();
            e.write_to(&mut buf).unwrap();
            String::from_utf8(buf).unwrap()
        };
        let out_ab = emit_both(false);
        let out_ba = emit_both(true);
        assert_eq!(
            out_ab, out_ba,
            "output must be deterministic across target order"
        );
        assert!(out_ab.contains(r#""source_file":"services/billing/app.py","line":5"#));
        assert!(out_ab.contains(r#""source_file":"services/shop/main.py","line":2"#));

        // 2. Same scope with different location still fails closed (intra-scope strictness).
        let mut e = Emitter::new();
        {
            let mut sc = e.scope("services/billing");
            sc.entity("id:1", "T", attrs.clone(), "services/billing/a.py", 1)
                .unwrap();
            let err = sc
                .entity("id:1", "T", attrs.clone(), "services/billing/b.py", 2)
                .unwrap_err();
            assert!(
                err.message
                    .contains("emitted twice in scope 'services/billing'"),
                "{err}"
            );
        }

        // 3. Distinct scopes with conflicting type or attrs fail closed naming both scopes.
        let mut e = Emitter::new();
        e.scope("services/billing")
            .entity("id:1", "T", attrs.clone(), "services/billing/a.py", 1)
            .unwrap();
        let mut diff_attrs = attrs.clone();
        diff_attrs.insert("package".into(), serde_json::json!("other"));
        let err = e
            .scope("services/shop")
            .entity("id:1", "T", diff_attrs, "services/shop/b.py", 1)
            .unwrap_err();
        assert!(
            err.message
                .contains("conflicting type or attributes between scope 'services/billing' and scope 'services/shop'"),
            "{err}"
        );
        let err_ty = e
            .scope("services/shop")
            .entity("id:1", "OtherType", attrs, "services/shop/b.py", 1)
            .unwrap_err();
        assert!(
            err_ty.message.contains("conflicting type or attributes"),
            "{err_ty}"
        );
    }
}
