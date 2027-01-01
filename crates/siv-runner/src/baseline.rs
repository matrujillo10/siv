//! Monotonic baselines and stable violation fingerprints (ADR-013).
//!
//! * [`fingerprint`]: the line- and parameter-independent identity of a violation, keyed by the
//!   rule name and the violating tuple (never by `source_file:line` or rule parameters).
//! * [`params_hash`]: header audit metadata recording which rule parameters a baseline file was
//!   frozen/refreshed under.
//! * [`BaselineFile`] / [`load_baselines`]: the committed `siv/baselines/<rule>.json` files.
//! * [`stamp_fingerprints`] / [`apply_baselines`]: the single host-side place where fingerprints are
//!   computed and where `BASELINED` / stale-entry semantics are applied to the consolidated verdicts.
//! * [`plan_baseline`] / [`apply_plan`]: `siv baseline freeze|prune`.
//! * [`check_against`]: `siv baseline check --against <git-ref>`.

use crate::declarative::GLOBAL_ENTITY_ID;
use serde::{Deserialize, Serialize};
use siv_ir::verdict::{
    BackendVerdict, BaselineEntry, ExemptedFinding, Finding, GuaranteeReport, InvariantVerdict,
    VerdictStatus,
};
use siv_store::sha256_hex;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

/// `schema_version` of the baseline files this build writes (`v2` parameter-independent
/// fingerprints). Legacy `schema_version = 1` files written by older builds are still read,
/// validated against the `v1` formula, and migrated on `freeze`/`prune`.
pub const BASELINE_SCHEMA_VERSION: u32 = 2;
/// Legacy `schema_version` accepted on read during the `v1` -> `v2` transition (ADR-013).
pub const LEGACY_BASELINE_SCHEMA_VERSION: u32 = 1;
/// Directory (relative to the project root) holding one baseline file per rule.
pub const BASELINE_DIR: &str = "siv/baselines";
/// Current fingerprint scheme tag, the first bytes of the hashed preimage.
const FINGERPRINT_VERSION: &str = "v2";
/// Legacy fingerprint scheme tag (`main` `schema_version = 1`), which embedded `params_hash`.
const LEGACY_FINGERPRINT_VERSION: &str = "v1";
const GIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Safe git environment variables forwarded when running local read-only git checks.
/// Repo-redirecting variables (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`,
/// `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`, etc.) are intentionally excluded
/// so `--project /other/repo` works inside git hooks.
const SAFE_GIT_ENV: &[&str] = &[
    "GIT_ATTR_NOSYSTEM",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_SYSTEM",
    "GIT_EXEC_PATH",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_OPTIONAL_LOCKS",
    "GIT_PAGER",
];

#[derive(Debug, Error)]
pub enum BaselineError {
    #[error("baseline file {path}: {message}")]
    Invalid { path: String, message: String },
    #[error("{0}")]
    Io(String),
    #[error("{0}")]
    Git(String),
}

// ---------------------------------------------------------------------------------------------
// Fingerprints
// ---------------------------------------------------------------------------------------------

/// Canonical JSON: object keys sorted by byte order, no insignificant whitespace.
fn write_canonical(value: &serde_json::Value, out: &mut String) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).expect("string serializes"));
                out.push(':');
                write_canonical(&map[k], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&serde_json::to_string(scalar).expect("scalar serializes")),
    }
}

/// `sha256:<hex>` of the canonical sorted JSON of a rule's resolved parameters (ADR-013 §1).
/// A rule without parameters hashes the text `{}`.
pub fn params_hash(params: &BTreeMap<String, serde_json::Value>) -> String {
    let mut canonical = String::new();
    let object: serde_json::Map<String, serde_json::Value> =
        params.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    write_canonical(&serde_json::Value::Object(object), &mut canonical);
    format!("sha256:{}", sha256_hex(canonical.as_bytes()))
}

/// `sha256:<hex>` fingerprint of one violation (ADR-013 §1, `v2`). The hashed bytes are exactly
/// `"v2" 0x00 rule_name 0x00` followed by each tuple id encoded as `<utf8_byte_len>:<id>\n`,
/// where `ids` are the ordered ids of the violating tuple (empty for a global rule).
/// Length-prefixing avoids delimiter collisions for any entity id bytes.
///
/// Rule parameters are intentionally excluded from the `v2` fingerprint (they are recorded in the
/// baseline file header as audit metadata) so changing parameters keeps pre-existing debt
/// `BASELINED`, flags newly caught violations as `FAIL`, and marks resolved entries as `stale`.
pub fn fingerprint<S: AsRef<str>>(rule_name: &str, ids: &[S]) -> String {
    siv_store::comparison::format_identity(&fingerprint_bytes(rule_name, ids))
}

pub(crate) fn fingerprint_bytes<S: AsRef<str>>(rule_name: &str, ids: &[S]) -> [u8; 32] {
    let mut preimage = Vec::new();
    preimage.extend_from_slice(FINGERPRINT_VERSION.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(rule_name.as_bytes());
    preimage.push(0);
    for id in ids {
        let bytes = id.as_ref().as_bytes();
        preimage.extend_from_slice(bytes.len().to_string().as_bytes());
        preimage.push(b':');
        preimage.extend_from_slice(bytes);
        preimage.push(b'\n');
    }
    siv_store::comparison::sha256_bytes(&preimage)
}

/// Legacy `v1` violation fingerprint (`main` `schema_version = 1`): `"v1" 0x00 rule_name 0x00
/// params_hash 0x00` followed by each tuple id encoded as `<utf8_byte_len>:<id>\n`. Used to
/// authenticate pre-transition `schema_version = 1` baseline files on read (ADR-013).
pub fn fingerprint_v1<S: AsRef<str>>(rule_name: &str, params_hash: &str, ids: &[S]) -> String {
    let mut preimage = Vec::new();
    preimage.extend_from_slice(LEGACY_FINGERPRINT_VERSION.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(rule_name.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(params_hash.as_bytes());
    preimage.push(0);
    for id in ids {
        let bytes = id.as_ref().as_bytes();
        preimage.extend_from_slice(bytes.len().to_string().as_bytes());
        preimage.push(b':');
        preimage.extend_from_slice(bytes);
        preimage.push(b'\n');
    }
    format!("sha256:{}", sha256_hex(&preimage))
}

/// Transitional `v1` violation fingerprint (produced by interim builds such as `ed71b9b` that
/// omitted `params_hash` while still writing `schema_version = 1`): `"v1" 0x00 rule_name 0x00`
/// followed by each tuple id encoded as `<utf8_byte_len>:<id>\n`. Accepted on read for
/// `schema_version = 1` files when every entry in the file consistently uses this scheme.
///
/// Limitation: because this interim scheme omitted `params_hash` from its preimage, validating it
/// authenticates `(rule_name, tuple)` integrity against `entry.fingerprint` but does **not**
/// cryptographically bind the file header's `params_hash`, and migrating to `v2` cannot recover
/// that binding.
pub fn fingerprint_v1_unparameterized<S: AsRef<str>>(rule_name: &str, ids: &[S]) -> String {
    let mut preimage = Vec::new();
    preimage.extend_from_slice(LEGACY_FINGERPRINT_VERSION.as_bytes());
    preimage.push(0);
    preimage.extend_from_slice(rule_name.as_bytes());
    preimage.push(0);
    for id in ids {
        let bytes = id.as_ref().as_bytes();
        preimage.extend_from_slice(bytes.len().to_string().as_bytes());
        preimage.push(b':');
        preimage.extend_from_slice(bytes);
        preimage.push(b'\n');
    }
    format!("sha256:{}", sha256_hex(&preimage))
}

/// The ids a finding is fingerprinted with: its full tuple when it has one, nothing for a global
/// rule's finding, and `[entity_id]` for a finding that carries only an `entity_id` (a custom
/// Back-end: its protocol reports no tuple and a tuple is never invented).
pub fn violation_ids(f: &Finding) -> Vec<String> {
    violation_id_slice(f).to_vec()
}

pub(crate) fn violation_id_slice(f: &Finding) -> &[String] {
    if !f.tuple.is_empty() {
        &f.tuple
    } else if f.entity_id == GLOBAL_ENTITY_ID {
        &[]
    } else {
        std::slice::from_ref(&f.entity_id)
    }
}

/// Stamps every finding of every back-end verdict with its ADR-013 fingerprint.
///
/// `_params_hashes` is retained for caller compatibility; rule parameters are stored in the
/// baseline file header as audit metadata rather than inside the violation fingerprint.
pub fn stamp_fingerprints(
    backend_verdicts: &mut [BackendVerdict],
    _params_hashes: &BTreeMap<String, String>,
) {
    for bv in backend_verdicts {
        for f in &mut bv.findings {
            f.fingerprint = fingerprint(&bv.rule, violation_id_slice(f));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Baseline files
// ---------------------------------------------------------------------------------------------

/// Optional evidence for a measured rule. Top-level fields are reserved
/// by the format, whereas entries have always allowed arbitrary metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenMeasurements {
    pub field: String,
    pub values: BTreeMap<String, i64>,
}

/// `siv/baselines/<rule>.json` (ADR-013 §2): entries sorted by fingerprint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaselineFile {
    pub schema_version: u32,
    pub rule: String,
    pub params_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<FrozenMeasurements>,
    pub entries: Vec<BaselineEntry>,
}

impl BaselineFile {
    pub fn new(rule: &str, params_hash: &str, mut entries: Vec<BaselineEntry>) -> Self {
        entries.sort_by(|a, b| a.fingerprint.cmp(&b.fingerprint));
        Self {
            schema_version: BASELINE_SCHEMA_VERSION,
            rule: rule.to_string(),
            params_hash: params_hash.to_string(),
            frozen: None,
            entries,
        }
    }

    /// Deterministic file content: pretty JSON, entries sorted by fingerprint, trailing newline.
    pub fn render(&self) -> String {
        let mut sorted = self.clone();
        sorted
            .entries
            .sort_by(|a, b| a.fingerprint.cmp(&b.fingerprint));
        let mut text = serde_json::to_string_pretty(&sorted).expect("baseline serializes");
        text.push('\n');
        text
    }

    /// Canonical `v2` `(rule, tuple)` fingerprint for an entry of this file. For
    /// `schema_version = 2` this is `entry.fingerprint` verbatim; for legacy `schema_version = 1`
    /// files (already validated against `fingerprint_v1` in [`Self::parse`]), this derives the
    /// parameter-independent `v2` identity from `(self.rule, entry.tuple)`.
    pub fn canonical_fingerprint(&self, entry: &BaselineEntry) -> String {
        if self.schema_version == BASELINE_SCHEMA_VERSION {
            entry.fingerprint.clone()
        } else {
            fingerprint(&self.rule, &entry.tuple)
        }
    }

    /// The measured field is part of the grant, never the violation ID.
    /// Changing the field requires a new grant. A retained field's original
    /// reading is immutable even when a project allows new grants.
    pub(crate) fn check_frozen(&self, previous: &Self) -> Result<(), BaselineError> {
        let (Some(current), Some(old)) = (&self.frozen, &previous.frozen) else {
            return Ok(());
        };
        if current.field != old.field {
            return Ok(());
        }
        for (id, reading) in &current.values {
            if old.values.get(id).is_some_and(|prior| prior != reading) {
                return Err(BaselineError::Invalid {
                    path: format!("{BASELINE_DIR}/{}.json", self.rule),
                    message: format!(
                        "frozen evidence changed for {id}. Restore the recorded value or remove the entry"
                    ),
                });
            }
        }
        Ok(())
    }

    pub(crate) fn frozen_field(&self) -> Option<&str> {
        self.frozen.as_ref().map(|m| m.field.as_str())
    }

    /// Parses and validates one baseline file (`schema_version` 1 or 2). `expected_rule` is the
    /// rule named by the file name.
    pub fn parse(text: &str, expected_rule: &str, path: &str) -> Result<Self, BaselineError> {
        let invalid = |message: String| BaselineError::Invalid {
            path: path.to_string(),
            message,
        };
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|e| invalid(format!("not valid JSON: {e}")))?;
        match value.get("schema_version").and_then(|v| v.as_u64()) {
            Some(v)
                if v == u64::from(BASELINE_SCHEMA_VERSION)
                    || v == u64::from(LEGACY_BASELINE_SCHEMA_VERSION) => {}
            Some(other) => {
                return Err(invalid(format!(
                    "unsupported schema_version {other} (this siv reads schema_version {LEGACY_BASELINE_SCHEMA_VERSION} or {BASELINE_SCHEMA_VERSION} and writes schema_version {BASELINE_SCHEMA_VERSION})"
                )));
            }
            None => {
                return Err(invalid(format!(
                    "missing or non-integer `schema_version` (expected {LEGACY_BASELINE_SCHEMA_VERSION} or {BASELINE_SCHEMA_VERSION})"
                )));
            }
        }
        if let Some(frozen) = value.get("frozen")
            && (!frozen.is_object() || value["schema_version"] != BASELINE_SCHEMA_VERSION)
        {
            return Err(invalid(
                "`frozen` requires a schema_version 2 measurement object".into(),
            ));
        }
        let file: BaselineFile =
            serde_json::from_value(value).map_err(|e| invalid(e.to_string()))?;
        if file.rule != expected_rule {
            return Err(invalid(format!(
                "`rule` is '{}' but the file name says '{expected_rule}'",
                file.rule
            )));
        }
        if !is_sha256_spelling(&file.params_hash) {
            return Err(invalid(format!(
                "`params_hash` '{}' is not of the form sha256:<64 hex digits>",
                file.params_hash
            )));
        }
        if file.schema_version == LEGACY_BASELINE_SCHEMA_VERSION && file.entries.is_empty() {
            return Err(invalid(format!(
                "empty legacy schema_version {LEGACY_BASELINE_SCHEMA_VERSION} baseline for rule '{}' has no entries, \
                 so its historical v1 scheme (parameterized vs. unparameterized) cannot be verified \
                 (genuine siv builds delete empty baseline files; remove this file)",
                file.rule
            )));
        }

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum LegacyV1Scheme {
            WithParams,
            WithoutParams,
        }

        let mut seen = HashSet::new();
        let mut seen_canonical = HashSet::new();
        let mut legacy_scheme: Option<LegacyV1Scheme> = None;
        for entry in &file.entries {
            if !is_sha256_spelling(&entry.fingerprint) {
                return Err(invalid(format!(
                    "fingerprint '{}' is not of the form sha256:<64 hex digits>",
                    entry.fingerprint
                )));
            }
            if !seen.insert(entry.fingerprint.as_str()) {
                return Err(invalid(format!("duplicate entry {}", entry.fingerprint)));
            }
            if file.schema_version == LEGACY_BASELINE_SCHEMA_VERSION {
                let with_params = fingerprint_v1(&file.rule, &file.params_hash, &entry.tuple);
                let without_params = fingerprint_v1_unparameterized(&file.rule, &entry.tuple);
                let matched_scheme = if entry.fingerprint == with_params {
                    Some(LegacyV1Scheme::WithParams)
                } else if entry.fingerprint == without_params {
                    Some(LegacyV1Scheme::WithoutParams)
                } else {
                    None
                };
                match (legacy_scheme, matched_scheme) {
                    (None, Some(s)) => legacy_scheme = Some(s),
                    (Some(expected_s), Some(actual_s)) if expected_s == actual_s => {}
                    (Some(_), Some(_)) => {
                        return Err(invalid(format!(
                            "entry {} mixes legacy schema_version {LEGACY_BASELINE_SCHEMA_VERSION} fingerprint schemes \
                             (parameterized and unparameterized) within the same file for rule '{}' \
                             (hand-edited? recreate it with `siv baseline freeze --rule {}`)",
                            entry.fingerprint, file.rule, file.rule
                        )));
                    }
                    (_, None) => {
                        return Err(invalid(format!(
                            "entry {} does not match its tuple {:?} for rule '{}' under either historical legacy \
                             schema_version {LEGACY_BASELINE_SCHEMA_VERSION} formula (parameterized or unparameterized) \
                             (hand-edited? recreate it with `siv baseline freeze --rule {}`)",
                            entry.fingerprint, entry.tuple, file.rule, file.rule
                        )));
                    }
                }
            } else {
                let expected = fingerprint(&file.rule, &entry.tuple);
                if entry.fingerprint != expected {
                    return Err(invalid(format!(
                        "entry {} does not match its tuple {:?} for rule '{}' \
                         (hand-edited? recreate it with `siv baseline freeze`)",
                        entry.fingerprint, entry.tuple, file.rule
                    )));
                }
            }
            if !seen_canonical.insert(file.canonical_fingerprint(entry)) {
                return Err(invalid(format!(
                    "duplicate tuple {:?} for rule '{}'",
                    entry.tuple, file.rule
                )));
            }
        }
        if let Some(frozen) = &file.frozen
            && (frozen.field.is_empty()
                || frozen.values.len() != seen.len()
                || frozen.values.keys().any(|id| !seen.contains(id.as_str())))
        {
            return Err(invalid(
                "`frozen` requires a field and one frozen integer for each entry fingerprint"
                    .into(),
            ));
        }
        Ok(file)
    }
}

fn is_sha256_spelling(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// A rule name is a dotted identifier; refuse anything that could leave `siv/baselines/`.
fn baseline_path(project_root: &Path, rule: &str) -> Result<PathBuf, BaselineError> {
    let safe = !rule.is_empty()
        && !rule.starts_with('.')
        && !rule.contains("..")
        && rule
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    if !safe {
        return Err(BaselineError::Io(format!(
            "rule name '{rule}' cannot be used as a baseline file name"
        )));
    }
    Ok(project_root.join(BASELINE_DIR).join(format!("{rule}.json")))
}

/// Loads every `siv/baselines/*.json`, keyed by rule name. A missing directory means no
/// baselines; an unreadable, invalid or unknown-schema file is an error (never ignored).
pub fn load_baselines(
    project_root: &Path,
) -> Result<BTreeMap<String, BaselineFile>, BaselineError> {
    let dir = project_root.join(BASELINE_DIR);
    let mut out = BTreeMap::new();
    if !dir.exists() {
        return Ok(out);
    }
    let read = fs::read_dir(&dir)
        .map_err(|e| BaselineError::Io(format!("cannot read {}: {e}", dir.display())))?;
    let mut paths = Vec::new();
    for entry in read {
        let entry =
            entry.map_err(|e| BaselineError::Io(format!("cannot read {}: {e}", dir.display())))?;
        let path = entry.path();
        if path.is_file() && path.extension().is_some_and(|e| e == "json") {
            paths.push(path);
        }
    }
    paths.sort();
    for path in paths {
        let display = path.display().to_string();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let text = fs::read_to_string(&path)
            .map_err(|e| BaselineError::Io(format!("cannot read {display}: {e}")))?;
        let file = BaselineFile::parse(&text, &stem, &display)?;
        out.insert(stem, file);
    }
    Ok(out)
}

/// Writes `bytes` to `path` atomically (temp file in the same directory, then rename).
fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<(), BaselineError> {
    let dir = path.parent().expect("baseline path has a parent");
    fs::create_dir_all(dir)
        .map_err(|e| BaselineError::Io(format!("cannot create {}: {e}", dir.display())))?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("baseline"),
        std::process::id()
    ));
    fs::write(&tmp, bytes)
        .map_err(|e| BaselineError::Io(format!("cannot write {}: {e}", tmp.display())))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        BaselineError::Io(format!("cannot replace {}: {e}", path.display()))
    })
}

// ---------------------------------------------------------------------------------------------
// `siv run`: matching findings against baselines
// ---------------------------------------------------------------------------------------------

/// The stable storage key follows tuple order. The source spelling is
/// retained for diagnostics and checking the reading that produced a finding.
#[derive(Debug, Clone)]
pub struct Measurement {
    key: String,
    path: String,
}

/// Baseline facts of one run that are not part of the JSON report.
#[derive(Debug, Clone, Default)]
pub struct BaselineState {
    /// Cross-snapshot findings cannot be frozen as standing permissions.
    pub temporal_rules: BTreeSet<String>,
    /// Rules the project evaluates (formal and opaque).
    pub active_rules: BTreeSet<String>,
    /// Rule declarations with explicit author permission, independent of project selection.
    pub eligible_rules: BTreeSet<String>,
    /// Field paths that must be present on every newly frozen violation.
    pub required_measurements: BTreeMap<String, Measurement>,
    /// Legacy files excluded from the protected reference's accepted debt.
    pub ignored_reference_rules: BTreeSet<String>,
    /// Params hash of every active rule instance.
    pub params_hashes: BTreeMap<String, String>,
    /// The baseline files loaded at the start of the run.
    pub files: BTreeMap<String, BaselineFile>,
    /// Rules whose evaluation was conclusive (every Back-end passed or failed with findings, consolidated status
    /// `PASS`/`FAIL`): only these can have stale entries or be frozen.
    pub conclusive: BTreeSet<String>,
}

impl BaselineState {
    /// Raw evidence can be revisited under a different policy. Both witness
    /// ordering and verdict partitioning must use the currently eligible file.
    pub(crate) fn records(&self, rule: &str) -> Option<RuleBaseline<'_>> {
        let file = self.files.get(rule)?;
        if !self.eligible_rules.contains(rule) || self.temporal_rules.contains(rule) {
            return None;
        }
        Some(RuleBaseline {
            file,
            measurement: self.required_measurements.get(rule),
            by_id: file
                .entries
                .iter()
                .map(|e| (file.canonical_fingerprint(e), e))
                .collect(),
        })
    }

    /// Validate author permission before extraction. An unknown rule remains an orphan
    /// (reported by `warnings`), never a source of waivers for a different rule.
    pub(crate) fn check_permission(
        &mut self,
        env: &siv_lang::TypeEnv,
        reference: bool,
    ) -> Result<(), BaselineError> {
        // A pre-upgrade protected branch cannot be amended retroactively. Its
        // raw findings still constrain the candidate. Exclude unpermitted debt
        // *before* collecting comparison evidence, so re-enabling a waiver in
        // the candidate is subject to the normal baseline growth policy.
        self.required_measurements.clear();
        for (name, rule) in &env.rules {
            if !rule.allow_baseline && self.files.contains_key(name) {
                if reference {
                    self.files.remove(name);
                    self.ignored_reference_rules.insert(name.clone());
                    continue;
                }
                return Err(BaselineError::Invalid {
                    path: format!("{BASELINE_DIR}/{name}.json"),
                    message: format!(
                        "rule '{name}' does not declare `allow baseline`. Review and explicitly remove this baseline before running again"
                    ),
                });
            }
            if let Some(limit) = &rule.baseline_limit {
                let position = env
                    .resolved_rules
                    .get(name)
                    .and_then(|r| r.vars.iter().position(|v| v.var.name == limit.variable))
                    .ok_or_else(|| BaselineError::Invalid {
                        path: format!("{BASELINE_DIR}/{name}.json"),
                        message: format!("unknown subject for '{}' on '{name}'", limit.path()),
                    })?;
                self.required_measurements.insert(
                    name.clone(),
                    Measurement {
                        key: format!("{position}.{}", limit.field),
                        path: limit.path(),
                    },
                );
            }
            if let Some(file) = self.files.get(name) {
                let measurement = self.required_measurements.get(name);
                if measurement.map(|m| m.key.as_str()) != file.frozen_field() {
                    let need = measurement
                        .map(|m| format!("one frozen integer for '{}' (key '{}')", m.path, m.key))
                        .unwrap_or_else(|| "no frozen values".into());
                    return Err(BaselineError::Invalid {
                        path: format!("{BASELINE_DIR}/{name}.json"),
                        message: format!(
                            "rule '{name}' requires {need}. Restore the matching evidence or remove this baseline"
                        ),
                    });
                }
            }
        }
        self.eligible_rules = env
            .rules
            .values()
            .filter(|r| r.allow_baseline)
            .map(|r| r.name.clone())
            .collect();
        Ok(())
    }

    /// Rules with a baseline file but no active rule, and rules whose header `params_hash`
    /// differs from the current rule parameters (entries still match by `(rule, tuple)`
    /// fingerprint). Reported on stderr and in `GuaranteeReport.baseline_warnings`.
    pub fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for name in &self.ignored_reference_rules {
            out.push(format!(
                "ignored {BASELINE_DIR}/{name}.json because rule '{name}' lacks `allow baseline`"
            ));
        }
        for (rule, file) in &self.files {
            if !self.active_rules.contains(rule) {
                out.push(format!(
                    "baseline siv/baselines/{rule}.json belongs to no active rule and is not applied; \
                     restore the rule or explicitly remove this file when retiring the rule"
                ));
            } else {
                if file.schema_version == LEGACY_BASELINE_SCHEMA_VERSION {
                    out.push(format!(
                        "baseline siv/baselines/{rule}.json uses legacy schema_version {LEGACY_BASELINE_SCHEMA_VERSION}; \
                         existing entries are validated against legacy v1 fingerprints and matched by (rule, tuple); \
                         run `siv baseline migrate --rule {rule}` to convert it to schema_version {BASELINE_SCHEMA_VERSION} without re-evaluating or changing recorded debt"
                    ));
                }
                if let Some(current) = self.params_hashes.get(rule)
                    && *current != file.params_hash
                {
                    out.push(format!(
                        "baseline for rule '{rule}' was recorded with params_hash {} but the rule now resolves to {current}: \
                         existing entries still match by (rule, tuple) fingerprint; newly caught violations fail as new and resolved entries become stale; \
                         run `siv baseline prune --rule {rule}` (or `siv baseline freeze --rule {rule}`) to refresh the header",
                        file.params_hash
                    ));
                }
            }
        }
        out
    }
}

/// Keeps the first finding of each fingerprint (several Back-ends may report the same tuple). A
/// duplicate with a different message does not lose it: the distinct messages are joined with
/// ` | ` (a custom Back-end's explanation, e.g. its trace, is as useful as the declarative one).
fn dedupe_by_fingerprint(findings: Vec<Finding>) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::with_capacity(findings.len());
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for f in findings {
        if f.fingerprint.is_empty() {
            out.push(f);
            continue;
        }
        match index.get(&f.fingerprint) {
            Some(&i) => {
                let kept = &mut out[i];
                if !f.message.is_empty() && !kept.message.split(" | ").any(|m| m == f.message) {
                    kept.message.push_str(" | ");
                    kept.message.push_str(&f.message);
                }
            }
            None => {
                index.insert(f.fingerprint.clone(), out.len());
                out.push(f);
            }
        }
    }
    out
}

fn exempted_fingerprints(exemptions: &[ExemptedFinding]) -> HashSet<&str> {
    exemptions
        .iter()
        .map(|exemption| exemption.finding.fingerprint.as_str())
        .collect()
}

pub(crate) struct RuleBaseline<'a> {
    file: &'a BaselineFile,
    measurement: Option<&'a Measurement>,
    by_id: BTreeMap<String, &'a BaselineEntry>,
}

impl RuleBaseline<'_> {
    fn ceiling(&self, id: &str) -> Option<i64> {
        let frozen = self.file.frozen.as_ref()?;
        if frozen.field != self.measurement?.key {
            return None;
        }
        frozen.values.get(id).copied()
    }

    /// A recorded identity alone may still block when the measured value rose.
    pub(crate) fn accepts(&self, id: &str, f: &Finding) -> bool {
        if !self.by_id.contains_key(id) {
            return false;
        }
        match (&f.evidence.baseline, self.measurement) {
            (None, None) => self.file.frozen.is_none(),
            (Some(current), Some(m)) if current.field == m.path => self
                .ceiling(id)
                .is_some_and(|limit| current.current <= limit),
            _ => false,
        }
    }
}

/// Matches the findings of every consolidated verdict against its baseline file (ADR-013).
///
/// * Findings of one rule are de-duplicated by fingerprint (several Back-ends may report the same
///   tuple): the first one wins and keeps the distinct messages of the others.
/// * A finding whose fingerprint is in the baseline moves to `baselined_findings`. If every
///   violation of a `FAIL` rule is baselined, the rule is `BASELINED` (non-blocking) unless another
///   Back-end errored or lacks blocking evidence, in which case that status wins.
/// * Entries of the baseline that no longer occur are `stale_baseline_entries`, judged only for
///   conclusive rules; they turn a `PASS`/`BASELINED` rule into `FAIL` unless `allow_stale`.
///
/// `backend_verdicts` must already be fingerprint-stamped ([`stamp_fingerprints`]).
/// Pass the corresponding raw `exemptions` from the same run, or an empty slice when none
/// matched. These witness existing debt without creating new entries. Returns the number of
/// distinct exempted violations for the Guarantee Report.
pub fn apply_baselines(
    verdicts: &mut [InvariantVerdict],
    backend_verdicts: &[BackendVerdict],
    state: &mut BaselineState,
    allow_stale: bool,
    exemptions: &[ExemptedFinding],
) -> usize {
    let exempted = exempted_fingerprints(exemptions);
    // Evidence only applies to this run, even if the caller reuses a loaded state.
    state.conclusive.clear();
    for v in verdicts.iter_mut() {
        v.findings = dedupe_by_fingerprint(std::mem::take(&mut v.findings));

        let items: Vec<&BackendVerdict> = backend_verdicts
            .iter()
            .filter(|b| b.rule == v.rule)
            .collect();
        let conclusive = !items.is_empty()
            && items.iter().all(|b| b.has_conclusive_findings())
            && matches!(v.status, VerdictStatus::Pass | VerdictStatus::Fail);
        if conclusive {
            state.conclusive.insert(v.rule.clone());
        }

        let Some(recorded) = state.records(&v.rule) else {
            continue;
        };
        for finding in &mut v.findings {
            if let Some(reading) = &mut finding.evidence.baseline {
                reading.frozen = recorded.ceiling(&finding.fingerprint);
                if let Some(limit) = reading.frozen {
                    finding.message.push_str(&format!(
                        " ({} = {}, frozen limit = {})",
                        reading.field, reading.current, limit
                    ));
                }
            }
        }
        let accepted = |f: &Finding| recorded.accepts(&f.fingerprint, f);
        let (baselined, new): (Vec<Finding>, Vec<Finding>) = std::mem::take(&mut v.findings)
            .into_iter()
            .partition(|f| accepted(f));
        v.findings = new;
        v.baselined_findings = baselined;

        if v.status == VerdictStatus::Fail {
            let blocking_fail = items.iter().any(|b| {
                b.status == VerdictStatus::Fail
                    && (b.findings.is_empty() || b.findings.iter().any(|f| !accepted(f)))
            });
            if !blocking_fail && !v.baselined_findings.is_empty() {
                if items.iter().any(|b| b.status == VerdictStatus::Error) {
                    v.status = VerdictStatus::Error;
                } else if items
                    .iter()
                    .any(|b| b.status == VerdictStatus::NoEvidence && b.blocking_no_evidence)
                {
                    v.status = VerdictStatus::NoEvidence;
                    v.blocking_no_evidence = true;
                } else {
                    v.status = VerdictStatus::Baselined;
                }
            }
        }

        if conclusive {
            let current: HashSet<&str> = v
                .findings
                .iter()
                .chain(&v.baselined_findings)
                .map(|f| f.fingerprint.as_str())
                .collect();
            let file = recorded.file;
            v.stale_baseline_entries = file
                .entries
                .iter()
                .filter(|e| {
                    let fp = file.canonical_fingerprint(e);
                    !current.contains(fp.as_str()) && !exempted.contains(fp.as_str())
                })
                .cloned()
                .collect();
            if !allow_stale
                && !v.stale_baseline_entries.is_empty()
                && matches!(v.status, VerdictStatus::Pass | VerdictStatus::Baselined)
            {
                v.status = VerdictStatus::Fail;
            }
        }
    }
    exempted.len()
}

// ---------------------------------------------------------------------------------------------
// `siv baseline freeze | prune`
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaselineCommand {
    /// Create a baseline, or tighten an existing one; adding entries needs `allow_grow`.
    Freeze { allow_grow: bool },
    /// Remove stale entries from conclusively evaluated rules. Never adds entries.
    Prune,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanAction {
    Unchanged,
    /// Create or rewrite the file.
    Write,
    /// The file would have no entries left (or its rule is gone): delete it.
    Delete,
}

/// What a baseline command does to one rule's file.
#[derive(Debug, Clone, PartialEq)]
pub struct RulePlan {
    pub rule: String,
    pub action: PlanAction,
    /// Whether a baseline file existed before.
    pub existed: bool,
    pub added: Vec<BaselineEntry>,
    pub removed: Vec<BaselineEntry>,
    pub kept: usize,
    file: Option<BaselineFile>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BaselinePlan {
    pub rules: Vec<RulePlan>,
}

#[derive(Debug, Error)]
pub enum PlanError {
    #[error("unknown rule '{0}': no active rule and no baseline file has that name")]
    UnknownRule(String),
    /// A temporal rule or one without a conclusive evaluation cannot be baselined or pruned.
    #[error("{}", format_refused(.0))]
    Refused(Vec<(String, String)>),
    /// New fingerprints would be added to an existing baseline without `--allow-grow`.
    #[error("{}", format_growth(.0))]
    Growth(Vec<(String, Vec<BaselineEntry>)>),
}

fn format_refused(items: &[(String, String)]) -> String {
    let mut s = String::from("refusing to update baselines (nothing was written):");
    for (rule, why) in items {
        s.push_str(&format!("\n  {rule}: {why}"));
    }
    s.push_str("\nresolve each issue above, or select other rules with `--rule <name>`");
    s
}

fn format_growth(items: &[(String, Vec<BaselineEntry>)]) -> String {
    let mut s = String::from(
        "refusing to add violations to an existing baseline without --allow-grow (nothing was written); new violations:",
    );
    for (rule, entries) in items {
        for e in entries {
            s.push_str(&format!("\n  {rule}: {}", describe_entry(e)));
        }
    }
    s
}

/// `fingerprint (tuple) at hint`, for messages.
pub fn describe_entry(e: &BaselineEntry) -> String {
    let tuple = if e.tuple.is_empty() {
        "<global>".to_string()
    } else {
        e.tuple.join(", ")
    };
    match &e.source_hint {
        Some(h) => format!("{} [{tuple}] at {h}", e.fingerprint),
        None => format!("{} [{tuple}]", e.fingerprint),
    }
}

fn new_entry(f: &Finding) -> BaselineEntry {
    BaselineEntry {
        fingerprint: f.fingerprint.clone(),
        tuple: violation_ids(f),
        source_hint: (!f.source_file.is_empty()).then(|| {
            if f.line == 0 {
                f.source_file.clone()
            } else {
                format!("{}:{}", f.source_file, f.line)
            }
        }),
        extra: BTreeMap::new(),
    }
}

/// Plans `siv baseline freeze|prune` from the report of a run (made with `allow_stale`, so the
/// verdicts show the real evaluation) and the baseline state of that run. All-or-nothing: any
/// refusal returns an error and nothing is planned.
pub fn plan_baseline(
    command: BaselineCommand,
    rule_filter: Option<&str>,
    report: &GuaranteeReport,
    state: &BaselineState,
) -> Result<BaselinePlan, PlanError> {
    let selected: Vec<String> = match rule_filter {
        Some(rule) => {
            if !state.active_rules.contains(rule) && !state.files.contains_key(rule) {
                return Err(PlanError::UnknownRule(rule.to_string()));
            }
            vec![rule.to_string()]
        }
        None => state
            .active_rules
            .iter()
            .chain(state.files.keys())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
    };

    let mut plan = BaselinePlan::default();
    let mut refused = Vec::new();
    let mut growth = Vec::new();
    let exempted = exempted_fingerprints(&report.exempted_findings);
    for rule in selected {
        if state.temporal_rules.contains(&rule) {
            if rule_filter.is_some() {
                return Err(PlanError::Refused(vec![(
                    rule,
                    "temporal rules do not support baselines".into(),
                )]));
            }
            continue;
        }
        let existing = state.files.get(&rule);
        if !state.active_rules.contains(&rule) {
            refused.push((
                rule,
                "rule is inactive. Restore it or explicitly remove its baseline when retiring the rule".into(),
            ));
            continue;
        }
        if !state.eligible_rules.contains(&rule) {
            if rule_filter.is_some() || existing.is_some() {
                refused.push((
                    rule,
                    "the rule author has not declared `allow baseline`".into(),
                ));
            }
            continue;
        }
        let verdict = report.verdicts.iter().find(|v| v.rule == rule);
        if !state.conclusive.contains(&rule) || verdict.is_none() {
            let freezing = matches!(command, BaselineCommand::Freeze { .. });
            if freezing || existing.is_some() {
                let status = verdict.map_or("not evaluated".to_string(), |v| v.status.to_string());
                refused.push((
                    rule,
                    format!(
                        "evaluation is {status}, not a conclusive PASS/FAIL. Each backend must pass or fail with findings"
                    ),
                ));
            }
            continue;
        }
        let verdict = verdict.expect("a conclusive rule has a verdict");
        let current_hash = state
            .params_hashes
            .get(&rule)
            .expect("active rule has a params hash");

        // A violation above its ceiling is still present. Retain the
        // original entry on prune, and never re-freeze it with --allow-grow.
        let kept_fps: HashSet<&str> = verdict
            .baselined_findings
            .iter()
            .chain(&verdict.findings)
            .map(|f| f.fingerprint.as_str())
            .collect();
        let mut frozen = existing.and_then(|old| old.frozen.clone());
        let measurement = state.required_measurements.get(&rule);
        let mut kept = Vec::new();
        let mut removed = Vec::new();
        if let Some(old) = existing {
            for e in &old.entries {
                let canonical_fp = old.canonical_fingerprint(e);
                if kept_fps.contains(canonical_fp.as_str())
                    || exempted.contains(canonical_fp.as_str())
                {
                    let mut upgraded = e.clone();
                    upgraded.fingerprint = canonical_fp;
                    kept.push(upgraded);
                } else {
                    if let Some(limits) = &mut frozen {
                        limits.values.remove(&canonical_fp);
                    }
                    removed.push(e.clone());
                }
            }
        }

        let mut added = Vec::new();
        if matches!(command, BaselineCommand::Freeze { .. }) {
            let mut seen: HashSet<_> = kept.iter().map(|e| e.fingerprint.as_str()).collect();
            for f in &verdict.findings {
                if seen.insert(f.fingerprint.as_str()) {
                    if let Some(m) = measurement {
                        let Some(reading) =
                            f.evidence.baseline.as_ref().filter(|r| r.field == m.path)
                        else {
                            refused.push((
                                rule.clone(),
                                format!(
                                    "cannot freeze {} without a measurement for '{}'",
                                    f.fingerprint, m.path
                                ),
                            ));
                            break;
                        };
                        let limits = frozen.get_or_insert_with(|| FrozenMeasurements {
                            field: m.key.clone(),
                            values: BTreeMap::new(),
                        });
                        limits.values.insert(f.fingerprint.clone(), reading.current);
                    }
                    added.push(new_entry(f));
                }
            }
            added.sort_by(|a, b| a.fingerprint.cmp(&b.fingerprint));
            if existing.is_some()
                && !added.is_empty()
                && matches!(command, BaselineCommand::Freeze { allow_grow: false })
            {
                growth.push((rule.clone(), added.clone()));
                continue;
            }
        }

        let kept_count = kept.len();
        let mut entries = kept;
        entries.extend(added.iter().cloned());
        let (action, file) = if entries.is_empty() {
            (
                if existing.is_some() {
                    PlanAction::Delete
                } else {
                    PlanAction::Unchanged
                },
                None,
            )
        } else {
            let mut file = BaselineFile::new(&rule, current_hash, entries);
            file.frozen = frozen;
            let unchanged = existing.is_some_and(|old| old.render() == file.render());
            (
                if unchanged {
                    PlanAction::Unchanged
                } else {
                    PlanAction::Write
                },
                Some(file),
            )
        };
        plan.rules.push(RulePlan {
            rule,
            action,
            existed: existing.is_some(),
            added,
            removed,
            kept: kept_count,
            file,
        });
    }
    if !refused.is_empty() {
        return Err(PlanError::Refused(refused));
    }
    if !growth.is_empty() {
        return Err(PlanError::Growth(growth));
    }
    Ok(plan)
}

/// Plans a pure, evaluation-free format conversion of committed `siv/baselines/*.json` files from
/// legacy `schema_version = 1` (either historical `v1` preimage) to `schema_version = 2` (ADR-013).
///
/// Unlike [`plan_baseline`] (`freeze` / `prune`), this never runs extractors or rules, never
/// creates baseline files for unbaselined rules, and never adds or removes recorded violations:
/// every rule name, historical header `params_hash`, `tuple`, `source_hint`, and extra per-entry
/// metadata is preserved verbatim, and files already at `schema_version = 2` are `Unchanged`
/// (idempotent).
pub fn plan_migrate(
    files: &BTreeMap<String, BaselineFile>,
    only_rule: Option<&str>,
) -> Result<BaselinePlan, PlanError> {
    let selected: Vec<String> = match only_rule {
        Some(rule) => {
            if !files.contains_key(rule) {
                return Err(PlanError::UnknownRule(rule.to_string()));
            }
            vec![rule.to_string()]
        }
        None => files.keys().cloned().collect(),
    };

    let mut plan = BaselinePlan::default();
    for rule in selected {
        let old = &files[&rule];
        if old.schema_version == BASELINE_SCHEMA_VERSION {
            plan.rules.push(RulePlan {
                rule,
                action: PlanAction::Unchanged,
                existed: true,
                added: Vec::new(),
                removed: Vec::new(),
                kept: old.entries.len(),
                file: None,
            });
            continue;
        }
        let upgraded_entries: Vec<BaselineEntry> = old
            .entries
            .iter()
            .map(|e| {
                let mut upgraded = e.clone();
                upgraded.fingerprint = old.canonical_fingerprint(e);
                upgraded
            })
            .collect();
        let file = BaselineFile::new(&old.rule, &old.params_hash, upgraded_entries);
        let kept = file.entries.len();
        plan.rules.push(RulePlan {
            rule,
            action: PlanAction::Write,
            existed: true,
            added: Vec::new(),
            removed: Vec::new(),
            kept,
            file: Some(file),
        });
    }
    Ok(plan)
}

/// Applies every write and delete in `plan` all-or-nothing: validates all paths and destination
/// kinds up front, snapshots existing files and stages every new file to a temp file before
/// modifying any live baseline file, and rolls back already-applied changes if a later rename or
/// delete fails.
pub fn apply_plan(project_root: &Path, plan: &BaselinePlan) -> Result<(), BaselineError> {
    enum Op {
        Write { path: PathBuf, content: String },
        Delete { path: PathBuf },
    }

    // Phase 0: Validate every rule path and target kind before touching the filesystem.
    let mut ops = Vec::new();
    let mut has_writes = false;
    for rp in &plan.rules {
        let path = baseline_path(project_root, &rp.rule)?;
        match rp.action {
            PlanAction::Unchanged => {}
            PlanAction::Write => {
                if path.is_dir() {
                    return Err(BaselineError::Io(format!(
                        "cannot write {}: destination is a directory",
                        path.display()
                    )));
                }
                let file = rp.file.as_ref().expect("a Write plan carries its file");
                ops.push(Op::Write {
                    path,
                    content: file.render(),
                });
                has_writes = true;
            }
            PlanAction::Delete => {
                if path.is_dir() {
                    return Err(BaselineError::Io(format!(
                        "cannot delete {}: destination is a directory",
                        path.display()
                    )));
                }
                if path.exists() {
                    ops.push(Op::Delete { path });
                }
            }
        }
    }
    if ops.is_empty() {
        return Ok(());
    }

    // Phase 1: Snapshot original contents and stage every write into a sibling temp file.
    enum StagedOp {
        Write {
            path: PathBuf,
            tmp: PathBuf,
            prev: Option<Vec<u8>>,
        },
        Delete {
            path: PathBuf,
            prev: Vec<u8>,
        },
    }

    let dir = project_root.join(BASELINE_DIR);
    let created_dir = if has_writes && !dir.exists() {
        fs::create_dir_all(&dir)
            .map_err(|e| BaselineError::Io(format!("cannot create {}: {e}", dir.display())))?;
        true
    } else {
        false
    };

    let mut staged: Vec<StagedOp> = Vec::with_capacity(ops.len());
    let cleanup_staged = |items: &[StagedOp]| {
        for item in items {
            if let StagedOp::Write { tmp, .. } = item {
                let _ = fs::remove_file(tmp);
            }
        }
    };

    for (idx, op) in ops.into_iter().enumerate() {
        match op {
            Op::Write { path, content } => {
                let prev = if path.exists() {
                    match fs::read(&path) {
                        Ok(bytes) => Some(bytes),
                        Err(e) => {
                            cleanup_staged(&staged);
                            if created_dir {
                                let _ = fs::remove_dir(&dir);
                            }
                            return Err(BaselineError::Io(format!(
                                "cannot read existing {}: {e}",
                                path.display()
                            )));
                        }
                    }
                } else {
                    None
                };
                let tmp = dir.join(format!(
                    ".{}.tmp-{}-{idx}",
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("baseline"),
                    std::process::id()
                ));
                if let Err(e) = fs::write(&tmp, content.as_bytes()) {
                    let _ = fs::remove_file(&tmp);
                    cleanup_staged(&staged);
                    if created_dir {
                        let _ = fs::remove_dir(&dir);
                    }
                    return Err(BaselineError::Io(format!(
                        "cannot write {}: {e}",
                        tmp.display()
                    )));
                }
                staged.push(StagedOp::Write { path, tmp, prev });
            }
            Op::Delete { path } => match fs::read(&path) {
                Ok(prev) => staged.push(StagedOp::Delete { path, prev }),
                Err(e) => {
                    cleanup_staged(&staged);
                    if created_dir {
                        let _ = fs::remove_dir(&dir);
                    }
                    return Err(BaselineError::Io(format!(
                        "cannot read existing {}: {e}",
                        path.display()
                    )));
                }
            },
        }
    }

    // Phase 2: Commit staged renames and deletes; roll back already-applied files on any error.
    let mut applied: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::with_capacity(staged.len());
    let mut staged_iter = staged.into_iter();
    while let Some(op) = staged_iter.next() {
        let res = match op {
            StagedOp::Write { path, tmp, prev } => match fs::rename(&tmp, &path) {
                Ok(()) => {
                    applied.push((path, prev));
                    Ok(())
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp);
                    Err(BaselineError::Io(format!(
                        "cannot replace {}: {e}",
                        path.display()
                    )))
                }
            },
            StagedOp::Delete { path, prev } => match fs::remove_file(&path) {
                Ok(()) => {
                    applied.push((path, Some(prev)));
                    Ok(())
                }
                Err(e) => Err(BaselineError::Io(format!(
                    "cannot delete {}: {e}",
                    path.display()
                ))),
            },
        };
        if let Err(err) = res {
            for rest in staged_iter {
                if let StagedOp::Write { tmp, .. } = rest {
                    let _ = fs::remove_file(tmp);
                }
            }
            let mut rollback_errs = Vec::new();
            for (path, prev) in applied.into_iter().rev() {
                match prev {
                    Some(bytes) => {
                        if let Err(re) = write_atomic_bytes(&path, &bytes) {
                            rollback_errs.push(format!("{}: {re}", path.display()));
                        }
                    }
                    None => {
                        if let Err(re) = fs::remove_file(&path) {
                            rollback_errs.push(format!("{}: {re}", path.display()));
                        }
                    }
                }
            }
            if created_dir {
                let _ = fs::remove_dir(&dir);
            }
            if rollback_errs.is_empty() {
                return Err(err);
            }
            return Err(BaselineError::Io(format!(
                "{err} (rollback also failed for: {})",
                rollback_errs.join("; ")
            )));
        }
    }
    Ok(())
}

/// Additions and measurement changes requiring review relative to a Git ref.
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineGrowth {
    pub rule: String,
    /// `true` when the working-tree file did not exist at the ref.
    pub new_file: bool,
    pub added: Vec<BaselineEntry>,
    pub reconfigured: Vec<BaselineEntry>,
}

fn run_git(
    project_root: &Path,
    args: &[&str],
) -> Result<siv_process::SubprocessOutput, BaselineError> {
    let spec = siv_process::SubprocessSpec::new("git", args.iter().copied())
        .cwd(project_root)
        .timeout(GIT_TIMEOUT)
        .env(
            siv_process::EnvPolicy::default()
                .pass(SAFE_GIT_ENV.iter().copied())
                .set("GIT_TERMINAL_PROMPT", "0"),
        )
        .address_space_limit(siv_process::AddressSpaceLimit::Unlimited);
    siv_process::run_subprocess(&spec)
        .map_err(|e| BaselineError::Git(format!("cannot run git: {e}")))
}

/// Compare working-tree baselines with the exact commit at `git_ref`. Report new
/// files, new fingerprints and retained grants whose measurement field changed.
/// Editing a retained value under the same field is invalid. Removals pass.
pub fn check_against(
    project_root: &Path,
    git_ref: &str,
) -> Result<Vec<BaselineGrowth>, BaselineError> {
    if git_ref.is_empty() || git_ref.starts_with('-') {
        return Err(BaselineError::Git(format!("invalid git ref '{git_ref}'")));
    }
    let local = load_baselines(project_root)?;

    let commit = format!("{git_ref}^{{commit}}");
    let verify = run_git(project_root, &["rev-parse", "--verify", "--quiet", &commit])?;
    if !verify.success() {
        return Err(BaselineError::Git(format!(
            "git ref '{git_ref}' does not resolve to a commit in the repository containing {} \
             (is it a git repository, and is the ref fetched?)",
            project_root.display()
        )));
    }
    let listing = run_git(
        project_root,
        &[
            "ls-tree",
            "-r",
            "-z",
            "--name-only",
            git_ref,
            "--",
            BASELINE_DIR,
        ],
    )?;
    if !listing.success() {
        return Err(BaselineError::Git(format!(
            "git ls-tree {git_ref} failed: {}",
            listing.stderr.trim()
        )));
    }
    let at_ref: BTreeSet<String> = listing
        .stdout_lossy()
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();

    let mut growth = Vec::new();
    for (rule, file) in &local {
        let rel = format!("{BASELINE_DIR}/{rule}.json");
        if !at_ref.contains(&rel) {
            growth.push(BaselineGrowth {
                rule: rule.clone(),
                new_file: true,
                added: file.entries.clone(),
                reconfigured: Vec::new(),
            });
            continue;
        }
        let spec = format!("{git_ref}:./{rel}");
        let shown = run_git(project_root, &["show", &spec])?;
        if !shown.success() {
            return Err(BaselineError::Git(format!(
                "git show {spec} failed: {}",
                shown.stderr.trim()
            )));
        }
        let old = BaselineFile::parse(&shown.stdout_lossy(), rule, &format!("{git_ref}:{rel}"))?;
        file.check_frozen(&old)?;
        let old_grants: HashSet<_> = old
            .entries
            .iter()
            .map(|e| old.canonical_fingerprint(e))
            .collect();
        let mut added = Vec::new();
        let mut reconfigured = Vec::new();
        for entry in &file.entries {
            if !old_grants.contains(&file.canonical_fingerprint(entry)) {
                added.push(entry.clone());
            } else if old.frozen_field() != file.frozen_field() {
                reconfigured.push(entry.clone());
            }
        }
        if !added.is_empty() || !reconfigured.is_empty() {
            growth.push(BaselineGrowth {
                rule: rule.clone(),
                new_file: false,
                added,
                reconfigured,
            });
        }
    }
    Ok(growth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `sha256` computed independently with Python's `hashlib` (using `\x00`, never `\0`
    /// before a digit, because `\03` in Python is octal `0x03`):
    /// - `params_hash = ("sha256:" + hashlib.sha256(b'{"column":"tenant_id","strict":true}').hexdigest()).encode()`
    /// - `v1 = "sha256:" + hashlib.sha256(b"v1\x00multi_tenant.require_column\x00" + params_hash + b"\x003:a:1\n3:b:2\n").hexdigest()`
    /// - `v1_unparam = "sha256:" + hashlib.sha256(b"v1\x00multi_tenant.require_column\x003:a:1\n3:b:2\n").hexdigest()`
    /// - `v2 = "sha256:" + hashlib.sha256(b"v2\x00multi_tenant.require_column\x003:a:1\n3:b:2\n").hexdigest()`
    const PARAMS_HASH_VECTOR: &str =
        "sha256:447f6fcfd48583195273202c914fc5674815d20c88ebc5cfdaf9b949ccead53a";
    const FINGERPRINT_V1_VECTOR: &str =
        "sha256:975235728618583f3ac87121ed0698068c17c83de92fd8f2e268fc36b96b9a82";
    const FINGERPRINT_V1_UNPARAM_VECTOR: &str =
        "sha256:9f31a8e329075d4558f345b112608942e9b88224c7c3c315311a71cf3a8f2590";
    const FINGERPRINT_VECTOR: &str =
        "sha256:867d81972c279935c1fa3215f68ffd1d5c2b5293324f4ad700a68f3ef24a0cc6";

    fn params() -> BTreeMap<String, serde_json::Value> {
        let mut p = BTreeMap::new();
        p.insert("strict".to_string(), json!(true));
        p.insert("column".to_string(), json!("tenant_id"));
        p
    }

    #[test]
    fn params_hash_is_the_sha256_of_canonical_sorted_json() {
        assert_eq!(params_hash(&params()), PARAMS_HASH_VECTOR);
        assert_eq!(
            params_hash(&BTreeMap::new()),
            format!("sha256:{}", sha256_hex(b"{}"))
        );
        // Nested objects are sorted too, arrays keep their order.
        let mut nested = BTreeMap::new();
        nested.insert("z".to_string(), json!({"b": [2, 1], "a": null}));
        let mut canonical = String::new();
        write_canonical(&json!({"z": {"b": [2, 1], "a": null}}), &mut canonical);
        assert_eq!(canonical, r#"{"z":{"a":null,"b":[2,1]}}"#);
        assert_eq!(
            params_hash(&nested),
            format!("sha256:{}", sha256_hex(br#"{"z":{"a":null,"b":[2,1]}}"#))
        );
    }

    #[test]
    fn fingerprint_has_the_exact_documented_byte_layout() {
        let fp = fingerprint("multi_tenant.require_column", &["a:1", "b:2"]);
        assert_eq!(fp, FINGERPRINT_VECTOR);
        // The same v2 layout, spelled out byte by byte (no params_hash in the fingerprint).
        let mut preimage = Vec::new();
        preimage.extend_from_slice(b"v2\x00multi_tenant.require_column\x003:a:1\n3:b:2\n");
        assert_eq!(fp, format!("sha256:{}", sha256_hex(&preimage)));
        // Legacy v1 layouts (used to validate schema_version 1 baselines on read).
        let fp_v1 = fingerprint_v1(
            "multi_tenant.require_column",
            PARAMS_HASH_VECTOR,
            &["a:1", "b:2"],
        );
        assert_eq!(fp_v1, FINGERPRINT_V1_VECTOR);
        let fp_v1_unparam =
            fingerprint_v1_unparameterized("multi_tenant.require_column", &["a:1", "b:2"]);
        assert_eq!(fp_v1_unparam, FINGERPRINT_V1_UNPARAM_VECTOR);
        // Global rule: empty tuple ends right after the last separator.
        let global = fingerprint::<&str>("r", &[]);
        assert_eq!(global, format!("sha256:{}", sha256_hex(b"v2\x00r\x00")));
    }

    #[test]
    fn fingerprint_is_sensitive_to_rule_and_tuple_order_not_params() {
        let a = fingerprint("r", &["x", "y"]);
        assert_ne!(a, fingerprint("r", &["y", "x"]));
        assert_ne!(a, fingerprint("r2", &["x", "y"]));
        // Length-prefixing keeps ["ab"] and ["a", "b"] apart, as well as delimiter bytes.
        assert_ne!(fingerprint("r", &["ab"]), fingerprint("r", &["a", "b"]));
        assert_ne!(fingerprint("r", &["a\x1fb"]), fingerprint("r", &["a", "b"]));
        assert_ne!(fingerprint("r", &["a\0b"]), fingerprint("r", &["a", "b"]));
        assert_ne!(fingerprint("r", &["1:a\n"]), fingerprint("r", &["a", ""]));
    }

    fn finding(entity: &str, tuple: &[&str]) -> Finding {
        Finding {
            evidence: Default::default(),
            rule: "r".into(),
            entity_id: entity.into(),
            tuple: tuple.iter().map(|s| s.to_string()).collect(),
            tuple_snapshots: Vec::new(),
            fingerprint: String::new(),
            message: String::new(),
            source_file: "f.sql".into(),
            line: 3,
        }
    }

    #[test]
    fn violation_ids_use_the_tuple_then_the_entity_and_never_invent() {
        assert_eq!(violation_ids(&finding("a", &["a", "b"])), vec!["a", "b"]);
        assert_eq!(violation_ids(&finding("a", &[])), vec!["a"]);
        assert!(violation_ids(&finding(GLOBAL_ENTITY_ID, &[])).is_empty());
    }

    #[test]
    fn baseline_file_round_trips_deterministically_sorted_by_fingerprint() {
        let ph = params_hash(&BTreeMap::new());
        let mk = |ids: &[&str]| BaselineEntry {
            fingerprint: fingerprint("r", ids),
            tuple: ids.iter().map(|s| s.to_string()).collect(),
            source_hint: Some("a.sql:1".into()),
            extra: BTreeMap::new(),
        };
        let file = BaselineFile::new("r", &ph, vec![mk(&["b"]), mk(&["a"]), mk(&["c"])]);
        let text = file.render();
        assert!(text.ends_with("}\n"));
        let fps: Vec<&str> = file
            .entries
            .iter()
            .map(|e| e.fingerprint.as_str())
            .collect();
        let mut sorted = fps.clone();
        sorted.sort();
        assert_eq!(fps, sorted);
        let back = BaselineFile::parse(&text, "r", "r.json").unwrap();
        assert_eq!(back, file);
        assert_eq!(back.render(), text);
        assert!(text.contains("\"schema_version\": 2"));
    }

    #[test]
    fn invalid_baseline_files_are_clear_errors() {
        let ph = params_hash(&BTreeMap::new());
        let good_fp = fingerprint("r", &["a"]);
        let ok = |entries: &str| {
            format!(
                r#"{{"schema_version":2,"rule":"r","params_hash":"{ph}","entries":[{entries}]}}"#
            )
        };
        let entry = format!(r#"{{"fingerprint":"{good_fp}","tuple":["a"]}}"#);
        assert!(BaselineFile::parse(&ok(&entry), "r", "p").is_ok());
        // Genuine legacy schema_version=1 files from both `main` (with params_hash) and interim
        // `ed71b9b` (without params_hash) validate cleanly, while tampering or mixing schemes fails.
        let v1_fp = fingerprint_v1("r", &ph, &["a"]);
        let v1_ok = format!(
            r#"{{"schema_version":1,"rule":"r","params_hash":"{ph}","entries":[{{"fingerprint":"{v1_fp}","tuple":["a"]}}]}}"#
        );
        assert!(BaselineFile::parse(&v1_ok, "r", "p").is_ok());
        let v1_unparam_fp = fingerprint_v1_unparameterized("r", &["a"]);
        let v1_unparam_ok = format!(
            r#"{{"schema_version":1,"rule":"r","params_hash":"{ph}","entries":[{{"fingerprint":"{v1_unparam_fp}","tuple":["a"]}}]}}"#
        );
        assert!(BaselineFile::parse(&v1_unparam_ok, "r", "p").is_ok());
        let err = |text: &str, rule: &str| {
            BaselineFile::parse(text, rule, "p")
                .unwrap_err()
                .to_string()
        };
        let v1_empty =
            format!(r#"{{"schema_version":1,"rule":"r","params_hash":"{ph}","entries":[]}}"#);
        assert!(err(&v1_empty, "r").contains("empty legacy schema_version 1"));
        assert!(err(&v1_empty, "r").contains("parameterized vs. unparameterized"));
        // Mixing main-v1 and ed71b9b-v1 entries inside one schema_version=1 file is rejected.
        let v1_unparam_b = fingerprint_v1_unparameterized("r", &["b"]);
        let v1_mixed = format!(
            r#"{{"schema_version":1,"rule":"r","params_hash":"{ph}","entries":[{{"fingerprint":"{v1_fp}","tuple":["a"]}},{{"fingerprint":"{v1_unparam_b}","tuple":["b"]}}]}}"#
        );
        assert!(err(&v1_mixed, "r").contains("mixes legacy schema_version 1"));
        // A schema_version=1 file carrying a v2 fingerprint or tampered tuple/params_hash is rejected.
        let v1_with_v2_fp = format!(
            r#"{{"schema_version":1,"rule":"r","params_hash":"{ph}","entries":[{entry}]}}"#
        );
        assert!(err(&v1_with_v2_fp, "r").contains("does not match its tuple"));
        let other_ph = params_hash(&BTreeMap::from([("x".to_string(), json!(1))]));
        let v1_tampered_ph = format!(
            r#"{{"schema_version":1,"rule":"r","params_hash":"{other_ph}","entries":[{{"fingerprint":"{v1_fp}","tuple":["a"]}}]}}"#
        );
        assert!(err(&v1_tampered_ph, "r").contains("does not match its tuple"));
        assert!(err("not json", "r").contains("not valid JSON"));
        assert!(err(r#"{"schema_version":3}"#, "r").contains("unsupported schema_version 3"));
        assert!(err(r#"{"rule":"r"}"#, "r").contains("schema_version"));
        assert!(err(&ok(&entry), "other").contains("file name says 'other'"));
        assert!(err(&ok(&format!("{entry},{entry}")), "r").contains("duplicate entry"));
        assert!(
            err(&ok(r#"{"fingerprint":"sha256:zz","tuple":[]}"#), "r").contains("not of the form")
        );
        // An entry whose fingerprint does not match its tuple (hand-edited).
        let forged = format!(r#"{{"fingerprint":"{good_fp}","tuple":["other"]}}"#);
        assert!(err(&ok(&forged), "r").contains("does not match its tuple"));
        // Unknown top-level field.
        let extra = ok(&entry).replace("\"entries\"", "\"surprise\":1,\"entries\"");
        assert!(err(&extra, "r").contains("surprise"));
    }

    #[test]
    fn baseline_path_cannot_escape_the_directory() {
        let root = Path::new("/p");
        assert!(baseline_path(root, "a.b_c-d").is_ok());
        for bad in ["", "../x", "a/b", ".hidden", "a..b", "a b"] {
            assert!(baseline_path(root, bad).is_err(), "{bad}");
        }
    }

    // ---- apply_baselines / plan_baseline on synthetic verdicts -------------------------------

    use siv_ir::verdict::{ErrorDetail, ErrorKind, L2Tier, Regime};

    fn stamped(rule: &str, entity: &str) -> Finding {
        let mut f = finding(entity, &[]);
        f.rule = rule.into();
        f.fingerprint = fingerprint(rule, &violation_ids(&f));
        f
    }

    fn backend(
        id: &str,
        rule: &str,
        status: VerdictStatus,
        findings: Vec<Finding>,
    ) -> BackendVerdict {
        BackendVerdict {
            backend_id: id.into(),
            rule: rule.into(),
            regime: Regime::ExactStatic,
            l2_tier: L2Tier::Uncertified,
            status,
            blocking_no_evidence: false,
            findings,
            error: (status == VerdictStatus::Error).then(|| ErrorDetail {
                kind: ErrorKind::Crash,
                backend_id: id.into(),
                elapsed_ms: 0,
                timeout_ms: 0,
                stderr_excerpt: "boom".into(),
            }),
            blind_spots: Vec::new(),
            entities_evaluated: Some(1),
            coverage_kind: siv_ir::verdict::CoverageKind::Entities,
        }
    }

    fn consolidate(rule: &str, backends: &[BackendVerdict]) -> InvariantVerdict {
        let meta = crate::aggregator::InvariantMeta {
            rule: rule.into(),
            summary: String::new(),
            docs: String::new(),
            docs_package: None,
            opaque: false,
        };
        crate::aggregator::aggregate_verdicts(&[meta], backends).remove(0)
    }

    fn state_with(rule: &str, entities: &[&str]) -> BaselineState {
        let ph = params_hash(&BTreeMap::new());
        let entries = entities
            .iter()
            .map(|e| {
                let f = stamped(rule, e);
                BaselineEntry {
                    fingerprint: f.fingerprint.clone(),
                    tuple: violation_ids(&f),
                    source_hint: None,
                    extra: BTreeMap::new(),
                }
            })
            .collect();
        let mut state = BaselineState::default();
        state.active_rules.insert(rule.into());
        state.eligible_rules.insert(rule.into());
        state.params_hashes.insert(rule.into(), ph.clone());
        state
            .files
            .insert(rule.into(), BaselineFile::new(rule, &ph, entries));
        state
    }

    #[test]
    fn baseline_matching_cannot_bypass_author_permission_in_a_manual_state() {
        let mut state = state_with("r", &["a"]);
        assert!(state.records("r").is_some());
        state.eligible_rules.clear();
        assert!(state.records("r").is_none());
        let backends = vec![backend(
            "decl",
            "r",
            VerdictStatus::Fail,
            vec![stamped("r", "a")],
        )];
        let mut verdicts = vec![consolidate("r", &backends)];
        apply_baselines(&mut verdicts, &backends, &mut state, true, &[]);
        assert_eq!(verdicts[0].status, VerdictStatus::Fail);
        assert_eq!(verdicts[0].findings.len(), 1);
        assert!(verdicts[0].baselined_findings.is_empty());
    }

    #[test]
    fn findings_reported_by_several_backends_are_deduplicated_by_fingerprint() {
        let backends = vec![
            backend(
                "decl",
                "r",
                VerdictStatus::Fail,
                vec![stamped("r", "a"), stamped("r", "b")],
            ),
            backend(
                "custom",
                "r",
                VerdictStatus::Fail,
                vec![stamped("r", "b"), stamped("r", "c")],
            ),
        ];
        let mut verdicts = vec![consolidate("r", &backends)];
        assert_eq!(verdicts[0].findings.len(), 4);
        let mut state = BaselineState::default();
        apply_baselines(&mut verdicts, &backends, &mut state, false, &[]);
        let ids: Vec<&str> = verdicts[0]
            .findings
            .iter()
            .map(|f| f.entity_id.as_str())
            .collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
        assert_eq!(verdicts[0].status, VerdictStatus::Fail);
    }

    #[test]
    fn raw_exemptions_preserve_debt_once_across_backends() {
        let backends = vec![
            backend("decl", "r", VerdictStatus::Pass, vec![]),
            backend("custom", "r", VerdictStatus::Pass, vec![]),
        ];
        let exemptions = ["decl", "custom"].map(|id| ExemptedFinding {
            backend_id: id.into(),
            finding: stamped("r", "a"),
            exceptions: vec!["legacy".into()],
        });
        let mut verdicts = vec![consolidate("r", &backends)];
        let mut state = state_with("r", &["a"]);
        let count = apply_baselines(&mut verdicts, &backends, &mut state, false, &exemptions);
        assert_eq!(count, 1);
        assert_eq!(verdicts[0].status, VerdictStatus::Pass);
        assert!(verdicts[0].stale_baseline_entries.is_empty());
        assert!(verdicts[0].baselined_findings.is_empty());
    }

    #[test]
    fn backend_findings_without_a_tuple_are_fingerprinted_with_the_entity_id() {
        let f = stamped("r", "item:1");
        assert_eq!(f.fingerprint, fingerprint("r", &["item:1"]));
    }

    #[test]
    fn all_findings_baselined_makes_the_rule_baselined_and_stale_entries_fail_it() {
        let backends = vec![backend(
            "d",
            "r",
            VerdictStatus::Fail,
            vec![stamped("r", "a")],
        )];
        let mut verdicts = vec![consolidate("r", &backends)];
        let mut state = state_with("r", &["a"]);
        apply_baselines(&mut verdicts, &backends, &mut state, false, &[]);
        assert_eq!(verdicts[0].status, VerdictStatus::Baselined);
        assert_eq!(verdicts[0].baselined_findings.len(), 1);
        assert!(verdicts[0].findings.is_empty());
        assert!(state.conclusive.contains("r"));

        // The violation is gone but its entry is still there: stale, fails unless allowed.
        let backends = vec![backend("d", "r", VerdictStatus::Pass, vec![])];
        for (allow_stale, expected) in [(false, VerdictStatus::Fail), (true, VerdictStatus::Pass)] {
            let mut verdicts = vec![consolidate("r", &backends)];
            let mut state = state_with("r", &["a"]);
            apply_baselines(&mut verdicts, &backends, &mut state, allow_stale, &[]);
            assert_eq!(verdicts[0].status, expected);
            assert_eq!(verdicts[0].stale_baseline_entries.len(), 1);
        }
    }

    #[test]
    fn a_baselined_fail_never_hides_an_error_or_blocking_evidence_gap_of_another_backend() {
        let fail = backend("d", "r", VerdictStatus::Fail, vec![stamped("r", "a")]);
        let errored = backend("c", "r", VerdictStatus::Error, vec![]);
        let mut blocking = backend("c", "r", VerdictStatus::NoEvidence, vec![]);
        blocking.blocking_no_evidence = true;

        for (other, expected) in [
            (errored, VerdictStatus::Error),
            (blocking, VerdictStatus::NoEvidence),
        ] {
            let backends = vec![fail.clone(), other];
            let mut verdicts = vec![consolidate("r", &backends)];
            assert_eq!(verdicts[0].status, VerdictStatus::Fail);
            let mut state = state_with("r", &["a"]);
            apply_baselines(&mut verdicts, &backends, &mut state, false, &[]);
            assert_eq!(verdicts[0].status, expected);
            assert_eq!(verdicts[0].baselined_findings.len(), 1);
            // Inconclusive: no staleness judgement and the rule cannot be frozen.
            assert!(!state.conclusive.contains("r"));
            assert!(verdicts[0].stale_baseline_entries.is_empty());
        }
    }

    #[test]
    fn temporal_rules_cannot_match_or_freeze_a_standing_baseline() {
        let backends = vec![backend(
            "decl",
            "r",
            VerdictStatus::Fail,
            vec![stamped("r", "a")],
        )];
        let mut verdicts = vec![consolidate("r", &backends)];
        let mut state = state_with("r", &["a"]);
        state.temporal_rules.insert("r".into());
        apply_baselines(&mut verdicts, &backends, &mut state, false, &[]);
        assert_eq!(verdicts[0].status, VerdictStatus::Fail);
        assert_eq!(verdicts[0].findings.len(), 1);
        assert!(verdicts[0].baselined_findings.is_empty());
        state.files.clear();
        let report =
            crate::aggregator::build_guarantee_report("p".into(), verdicts, vec![], vec![]).0;
        for command in [
            BaselineCommand::Freeze { allow_grow: true },
            BaselineCommand::Prune,
        ] {
            assert!(matches!(
                plan_baseline(command, Some("r"), &report, &state),
                Err(PlanError::Refused(_))
            ));
            assert!(
                plan_baseline(command, None, &report, &state)
                    .unwrap()
                    .rules
                    .is_empty()
            );
        }
    }

    #[test]
    fn a_failing_backend_without_findings_cannot_be_baselined() {
        let backends = vec![
            backend("d", "r", VerdictStatus::Fail, vec![stamped("r", "a")]),
            backend("c", "r", VerdictStatus::Fail, vec![]),
        ];
        let mut verdicts = vec![consolidate("r", &backends)];
        let mut state = state_with("r", &["a", "missing"]);
        state.conclusive.insert("r".into()); // A previous run cannot supply the missing evidence.
        apply_baselines(&mut verdicts, &backends, &mut state, false, &[]);
        assert_eq!(verdicts[0].status, VerdictStatus::Fail);
        assert!(verdicts[0].stale_baseline_entries.is_empty());
        assert!(!state.conclusive.contains("r"));
        let report =
            crate::aggregator::build_guarantee_report("p".into(), verdicts, vec![], vec![]).0;
        for command in [
            BaselineCommand::Prune,
            BaselineCommand::Freeze { allow_grow: true },
        ] {
            assert!(matches!(
                plan_baseline(command, None, &report, &state),
                Err(PlanError::Refused(_))
            ));
        }
    }

    #[test]
    fn warnings_name_orphan_baselines_and_params_mismatches() {
        let mut state = state_with("r", &["a"]);
        state.active_rules.clear();
        assert!(state.warnings()[0].contains("belongs to no active rule"));
        let mut state = state_with("r", &["a"]);
        state
            .params_hashes
            .insert("r".into(), "sha256:other".to_string());
        let w = state.warnings();
        assert!(
            w[0].contains("still match by (rule, tuple) fingerprint")
                && w[0].contains("params_hash")
                && w[0].contains("siv baseline prune"),
            "{w:?}"
        );
    }

    #[test]
    fn changed_params_preserve_fingerprints_warn_and_pass_check_against_after_prune() {
        let old_ph = params_hash(&BTreeMap::from([("floor".to_string(), json!(10))]));
        let new_ph = params_hash(&BTreeMap::from([("floor".to_string(), json!(20))]));
        assert_ne!(old_ph, new_ph);

        // Old baseline recorded `kept` and `resolved` under old_ph.
        let mut state = state_with("r", &["kept", "resolved"]);
        state.files.get_mut("r").unwrap().params_hash = old_ph.clone();
        state.params_hashes.insert("r".into(), new_ph.clone());

        // Commit the pre-change baseline into a temporary git repo.
        let tmp = std::env::temp_dir().join(format!("siv_params_fp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(BASELINE_DIR)).unwrap();
        let init = run_git(&tmp, &["init", "-q", "-b", "main"]).unwrap();
        assert!(init.success(), "{}", init.stderr);
        assert!(
            run_git(&tmp, &["config", "user.email", "t@example.com"])
                .unwrap()
                .success()
        );
        assert!(
            run_git(&tmp, &["config", "user.name", "t"])
                .unwrap()
                .success()
        );
        fs::write(
            tmp.join(BASELINE_DIR).join("r.json"),
            state.files["r"].render(),
        )
        .unwrap();
        assert!(run_git(&tmp, &["add", "."]).unwrap().success());
        assert!(
            run_git(&tmp, &["commit", "-q", "-m", "baseline"])
                .unwrap()
                .success()
        );

        // Under new_ph, `kept` still violates, `newly_caught` is new, and `resolved` is gone.
        let backends = vec![backend(
            "d",
            "r",
            VerdictStatus::Fail,
            vec![stamped("r", "kept"), stamped("r", "newly_caught")],
        )];
        let mut verdicts = vec![consolidate("r", &backends)];
        apply_baselines(&mut verdicts, &backends, &mut state, true, &[]);

        let w = state.warnings();
        assert_eq!(w.len(), 1);
        assert!(w[0].contains(&old_ph) && w[0].contains(&new_ph), "{w:?}");
        assert_eq!(verdicts[0].status, VerdictStatus::Fail);
        assert_eq!(
            verdicts[0]
                .baselined_findings
                .iter()
                .map(|f| f.entity_id.as_str())
                .collect::<Vec<_>>(),
            vec!["kept"]
        );
        assert_eq!(
            verdicts[0]
                .findings
                .iter()
                .map(|f| f.entity_id.as_str())
                .collect::<Vec<_>>(),
            vec!["newly_caught"]
        );
        assert_eq!(
            verdicts[0]
                .stale_baseline_entries
                .iter()
                .map(|e| e.tuple.as_slice())
                .collect::<Vec<_>>(),
            vec![&["resolved".to_string()][..]]
        );

        // `prune` refreshes the header's params_hash and removes stale entries without --allow-grow,
        // and `check_against` reports zero growth.
        let report =
            crate::aggregator::build_guarantee_report("p".into(), verdicts, vec![], vec![]).0;
        let plan = plan_baseline(BaselineCommand::Prune, None, &report, &state).unwrap();
        assert_eq!(plan.rules[0].action, PlanAction::Write);
        assert_eq!(plan.rules[0].kept, 1);
        assert_eq!(plan.rules[0].removed.len(), 1);
        assert!(plan.rules[0].added.is_empty());
        apply_plan(&tmp, &plan).unwrap();
        let refreshed = load_baselines(&tmp).unwrap();
        assert_eq!(refreshed["r"].params_hash, new_ph);
        assert_eq!(refreshed["r"].entries.len(), 1);
        assert!(check_against(&tmp, "main").unwrap().is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn freeze_refuses_a_new_grant_without_its_required_measurement() {
        let backends = vec![backend(
            "custom",
            "r",
            VerdictStatus::Fail,
            vec![stamped("r", "a")],
        )];
        let mut verdicts = vec![consolidate("r", &backends)];
        let mut state = state_with("r", &[]);
        state.required_measurements.insert(
            "r".into(),
            Measurement {
                key: "0.v".into(),
                path: "i.v".into(),
            },
        );
        apply_baselines(&mut verdicts, &backends, &mut state, true, &[]);
        let report =
            crate::aggregator::build_guarantee_report("p".into(), verdicts, vec![], vec![]).0;
        for allow_grow in [false, true] {
            let error = plan_baseline(
                BaselineCommand::Freeze { allow_grow },
                None,
                &report,
                &state,
            )
            .unwrap_err();
            assert!(matches!(error, PlanError::Refused(_)), "{error}");
            assert!(error.to_string().contains("i.v"), "{error}");
        }
    }

    #[test]
    fn freeze_never_grows_without_allow_grow_and_prune_never_adds() {
        let backends = vec![backend(
            "d",
            "r",
            VerdictStatus::Fail,
            vec![stamped("r", "a"), stamped("r", "new")],
        )];
        let mut verdicts = vec![consolidate("r", &backends)];
        let mut state = state_with("r", &["a", "gone"]);
        apply_baselines(&mut verdicts, &backends, &mut state, true, &[]);
        let report =
            crate::aggregator::build_guarantee_report("p".into(), verdicts, vec![], vec![]).0;

        let err = plan_baseline(
            BaselineCommand::Freeze { allow_grow: false },
            None,
            &report,
            &state,
        )
        .unwrap_err();
        assert!(matches!(err, PlanError::Growth(_)), "{err}");

        let plan = plan_baseline(
            BaselineCommand::Freeze { allow_grow: true },
            None,
            &report,
            &state,
        )
        .unwrap();
        let r = &plan.rules[0];
        assert_eq!((r.added.len(), r.removed.len(), r.kept), (1, 1, 1));

        let plan = plan_baseline(BaselineCommand::Prune, None, &report, &state).unwrap();
        let r = &plan.rules[0];
        assert_eq!((r.added.len(), r.removed.len(), r.kept), (0, 1, 1));
        assert_eq!(r.action, PlanAction::Write);
    }

    #[test]
    fn new_entry_omits_line_zero_from_source_hint() {
        let mut f = finding("a", &["a"]);
        f.line = 0;
        assert_eq!(new_entry(&f).source_hint.as_deref(), Some("f.sql"));
        f.line = 7;
        assert_eq!(new_entry(&f).source_hint.as_deref(), Some("f.sql:7"));
        f.source_file.clear();
        assert_eq!(new_entry(&f).source_hint, None);
    }

    #[test]
    fn run_git_ignores_repo_redirecting_env_vars() {
        assert!(!SAFE_GIT_ENV.contains(&"GIT_DIR"));
        assert!(!SAFE_GIT_ENV.contains(&"GIT_WORK_TREE"));
        assert!(!SAFE_GIT_ENV.contains(&"GIT_INDEX_FILE"));
        assert!(!SAFE_GIT_ENV.contains(&"GIT_COMMON_DIR"));
        assert!(!SAFE_GIT_ENV.contains(&"GIT_OBJECT_DIRECTORY"));
        assert!(!SAFE_GIT_ENV.contains(&"GIT_ALTERNATE_OBJECT_DIRECTORIES"));

        let tmp = std::env::temp_dir().join(format!("siv_git_env_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let init = run_git(&tmp, &["init", "-q", "-b", "main"]).unwrap();
        assert!(init.success(), "{}", init.stderr);
        let top = run_git(&tmp, &["rev-parse", "--show-toplevel"]).unwrap();
        assert!(top.success(), "{}", top.stderr);
        let expected = tmp.canonicalize().unwrap();
        let actual = PathBuf::from(top.stdout_lossy().trim())
            .canonicalize()
            .unwrap();
        assert_eq!(actual, expected);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn legacy_v1_baseline_reads_migrates_to_v2_and_blocks_new_debt_on_freeze_and_check_against() {
        let old_ph = params_hash(&BTreeMap::from([("floor".to_string(), json!(10))]));
        let new_ph = params_hash(&BTreeMap::from([("floor".to_string(), json!(20))]));

        // Genuine `main` schema_version=1 file with legacy v1 fingerprints (including params_hash).
        let legacy_entries = vec![
            BaselineEntry {
                fingerprint: fingerprint_v1("r", &old_ph, &["kept"]),
                tuple: vec!["kept".to_string()],
                source_hint: Some("db/a.sql:4".to_string()),
                extra: BTreeMap::new(),
            },
            BaselineEntry {
                fingerprint: fingerprint_v1("r", &old_ph, &["resolved"]),
                tuple: vec!["resolved".to_string()],
                source_hint: Some("db/b.sql:9".to_string()),
                extra: BTreeMap::new(),
            },
        ];
        let mut legacy_file = BaselineFile {
            schema_version: LEGACY_BASELINE_SCHEMA_VERSION,
            rule: "r".to_string(),
            params_hash: old_ph.clone(),
            frozen: None,
            entries: legacy_entries,
        };
        legacy_file
            .entries
            .sort_by(|a, b| a.fingerprint.cmp(&b.fingerprint));
        let legacy_json = legacy_file.render();
        assert!(legacy_json.contains("\"schema_version\": 1"));

        // Parses cleanly and preserves legacy schema_version=1 metadata.
        let parsed = BaselineFile::parse(&legacy_json, "r", "r.json").unwrap();
        assert_eq!(parsed.schema_version, LEGACY_BASELINE_SCHEMA_VERSION);

        // Commit the genuine legacy v1 file onto `main` in a temporary git repo.
        let tmp = std::env::temp_dir().join(format!("siv_legacy_v1_to_v2_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(BASELINE_DIR)).unwrap();
        assert!(
            run_git(&tmp, &["init", "-q", "-b", "main"])
                .unwrap()
                .success()
        );
        assert!(
            run_git(&tmp, &["config", "user.email", "t@example.com"])
                .unwrap()
                .success()
        );
        assert!(
            run_git(&tmp, &["config", "user.name", "t"])
                .unwrap()
                .success()
        );
        fs::write(tmp.join(BASELINE_DIR).join("r.json"), &legacy_json).unwrap();
        assert!(run_git(&tmp, &["add", "."]).unwrap().success());
        assert!(
            run_git(&tmp, &["commit", "-q", "-m", "v1 baseline"])
                .unwrap()
                .success()
        );

        // `check_against` with untouched v1 file passes with zero growth.
        assert!(check_against(&tmp, "main").unwrap().is_empty());

        // Run against the v1 baseline when params also changed: `kept` stays BASELINED, `new_one`
        // is FAIL, `resolved` is stale, and warnings report both legacy schema_version 1 and params_hash.
        let mut state = BaselineState::default();
        state.active_rules.insert("r".into());
        state.eligible_rules.insert("r".into());
        state.params_hashes.insert("r".into(), new_ph.clone());
        state.files.insert("r".into(), parsed.clone());

        let backends = vec![backend(
            "d",
            "r",
            VerdictStatus::Fail,
            vec![stamped("r", "kept"), stamped("r", "new_one")],
        )];
        let mut verdicts = vec![consolidate("r", &backends)];
        apply_baselines(&mut verdicts, &backends, &mut state, true, &[]);
        let warnings = state.warnings();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("legacy schema_version 1")),
            "{warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("params_hash")),
            "{warnings:?}"
        );
        assert_eq!(verdicts[0].status, VerdictStatus::Fail);
        assert_eq!(verdicts[0].baselined_findings.len(), 1);
        assert_eq!(verdicts[0].baselined_findings[0].entity_id, "kept");
        assert_eq!(verdicts[0].findings.len(), 1);
        assert_eq!(verdicts[0].findings[0].entity_id, "new_one");
        assert_eq!(verdicts[0].stale_baseline_entries.len(), 1);
        assert_eq!(
            verdicts[0].stale_baseline_entries[0].tuple,
            vec!["resolved"]
        );

        // `freeze` without `--allow-grow` refuses to accept `new_one`.
        let report_with_new =
            crate::aggregator::build_guarantee_report("p".into(), verdicts, vec![], vec![]).0;
        let err = plan_baseline(
            BaselineCommand::Freeze { allow_grow: false },
            None,
            &report_with_new,
            &state,
        )
        .unwrap_err();
        assert!(matches!(err, PlanError::Growth(_)), "{err}");

        // `prune` migrates v1 -> v2, drops `resolved`, preserves `kept` and its `source_hint`,
        // refreshes `params_hash`, and NEVER adds `new_one`.
        let plan = plan_baseline(BaselineCommand::Prune, None, &report_with_new, &state).unwrap();
        assert_eq!(plan.rules[0].action, PlanAction::Write);
        assert_eq!(plan.rules[0].kept, 1);
        assert_eq!(plan.rules[0].removed.len(), 1);
        assert!(plan.rules[0].added.is_empty());
        apply_plan(&tmp, &plan).unwrap();

        let migrated = load_baselines(&tmp).unwrap();
        let file = &migrated["r"];
        assert_eq!(file.schema_version, BASELINE_SCHEMA_VERSION);
        assert_eq!(file.params_hash, new_ph);
        assert_eq!(file.entries.len(), 1);
        assert_eq!(file.entries[0].tuple, vec!["kept"]);
        assert_eq!(file.entries[0].fingerprint, fingerprint("r", &["kept"]));
        assert_eq!(file.entries[0].source_hint.as_deref(), Some("db/a.sql:4"));

        // `check_against main` (v1 in git ref vs migrated v2 in working tree) reports zero growth!
        assert!(check_against(&tmp, "main").unwrap().is_empty());

        // Adding a new tuple to the migrated v2 file MUST fail `check_against main` (v1 -> v2).
        let grown_plan = plan_baseline(
            BaselineCommand::Freeze { allow_grow: true },
            None,
            &report_with_new,
            &state,
        )
        .unwrap();
        apply_plan(&tmp, &grown_plan).unwrap();
        let growth = check_against(&tmp, "main").unwrap();
        assert_eq!(growth.len(), 1);
        assert!(!growth[0].new_file);
        assert_eq!(growth[0].added.len(), 1);
        assert_eq!(growth[0].added[0].tuple, vec!["new_one"]);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn interim_ed71b9b_v1_baseline_and_extra_entry_metadata_migrate_cleanly_across_git_ref() {
        let ph = params_hash(&BTreeMap::from([("floor".to_string(), json!(10))]));
        let fp_kept = fingerprint_v1_unparameterized("r", &["kept"]);
        let fp_resolved = fingerprint_v1_unparameterized("r", &["resolved"]);
        let mut entries = vec![
            json!({
                "fingerprint": fp_kept,
                "tuple": ["kept"],
                "source_hint": "db/a.sql:4",
                "owner": "billing",
                "frozen": "2025-Q1",
                "reason": "legacy table",
                "meta": {"ticket": "ENG-42", "priority": 2}
            }),
            json!({
                "fingerprint": fp_resolved,
                "tuple": ["resolved"],
                "source_hint": "db/b.sql:9",
                "owner": "billing"
            }),
        ];
        entries.sort_by(|a, b| a["fingerprint"].as_str().cmp(&b["fingerprint"].as_str()));
        let interim_json = serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "rule": "r",
            "params_hash": ph,
            "entries": entries,
        }))
        .unwrap()
            + "\n";

        let parsed = BaselineFile::parse(&interim_json, "r", "r.json").unwrap();
        assert_eq!(parsed.schema_version, LEGACY_BASELINE_SCHEMA_VERSION);
        let kept_entry = parsed
            .entries
            .iter()
            .find(|e| e.tuple == vec!["kept"])
            .unwrap();
        assert_eq!(kept_entry.extra.get("owner"), Some(&json!("billing")));
        assert_eq!(kept_entry.extra.get("reason"), Some(&json!("legacy table")));
        assert_eq!(
            kept_entry.extra.get("meta"),
            Some(&json!({"priority": 2, "ticket": "ENG-42"}))
        );

        // Commit the genuine ed71b9b v1 baseline onto `main`.
        let tmp = std::env::temp_dir().join(format!("siv_ed71b9b_v1_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(BASELINE_DIR)).unwrap();
        assert!(
            run_git(&tmp, &["init", "-q", "-b", "main"])
                .unwrap()
                .success()
        );
        assert!(
            run_git(&tmp, &["config", "user.email", "t@example.com"])
                .unwrap()
                .success()
        );
        assert!(
            run_git(&tmp, &["config", "user.name", "t"])
                .unwrap()
                .success()
        );
        fs::write(tmp.join(BASELINE_DIR).join("r.json"), &interim_json).unwrap();
        assert!(run_git(&tmp, &["add", "."]).unwrap().success());
        assert!(
            run_git(&tmp, &["commit", "-q", "-m", "ed71b9b v1 baseline"])
                .unwrap()
                .success()
        );

        // `check_against` against the ed71b9b git ref passes with 0 growth.
        assert!(check_against(&tmp, "main").unwrap().is_empty());

        // Migrate with `prune`: preserves `kept`, its `source_hint`, AND all extra metadata.
        let mut state = BaselineState::default();
        state.active_rules.insert("r".into());
        state.eligible_rules.insert("r".into());
        state.params_hashes.insert("r".into(), ph.clone());
        state.files.insert("r".into(), parsed);
        let backends = vec![backend(
            "d",
            "r",
            VerdictStatus::Fail,
            vec![stamped("r", "kept"), stamped("r", "new_one")],
        )];
        let mut verdicts = vec![consolidate("r", &backends)];
        apply_baselines(&mut verdicts, &backends, &mut state, true, &[]);
        let report =
            crate::aggregator::build_guarantee_report("p".into(), verdicts, vec![], vec![]).0;

        let plan = plan_baseline(BaselineCommand::Prune, None, &report, &state).unwrap();
        apply_plan(&tmp, &plan).unwrap();

        let migrated = load_baselines(&tmp).unwrap();
        let file = &migrated["r"];
        assert_eq!(file.schema_version, BASELINE_SCHEMA_VERSION);
        assert_eq!(file.entries.len(), 1);
        assert_eq!(file.entries[0].tuple, vec!["kept"]);
        assert_eq!(file.entries[0].source_hint.as_deref(), Some("db/a.sql:4"));
        assert_eq!(file.entries[0].extra.get("owner"), Some(&json!("billing")));
        assert_eq!(file.entries[0].extra.get("frozen"), Some(&json!("2025-Q1")));
        assert!(file.frozen.is_none());
        assert_eq!(
            file.entries[0].extra.get("reason"),
            Some(&json!("legacy table"))
        );
        assert_eq!(
            file.entries[0].extra.get("meta"),
            Some(&json!({"priority": 2, "ticket": "ENG-42"}))
        );
        assert!(check_against(&tmp, "main").unwrap().is_empty());

        // Growing on top of the ed71b9b git ref is still caught by `check_against`.
        let grow = plan_baseline(
            BaselineCommand::Freeze { allow_grow: true },
            None,
            &report,
            &state,
        )
        .unwrap();
        apply_plan(&tmp, &grow).unwrap();
        let growth = check_against(&tmp, "main").unwrap();
        assert_eq!(growth.len(), 1);
        assert_eq!(growth[0].added.len(), 1);
        assert_eq!(growth[0].added[0].tuple, vec!["new_one"]);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn apply_plan_avoids_partial_writes_when_second_file_fails() {
        let ph = params_hash(&BTreeMap::new());
        let tmp = std::env::temp_dir().join(format!("siv_apply_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let bdir = tmp.join(BASELINE_DIR);
        fs::create_dir_all(&bdir).unwrap();

        // Pre-existing baseline for rule `a.first` that must remain byte-identical if `b.second` fails.
        let orig_a = BaselineFile::new(
            "a.first",
            &ph,
            vec![BaselineEntry {
                fingerprint: fingerprint("a.first", &["old_item"]),
                tuple: vec!["old_item".into()],
                source_hint: Some("a.sql:1".into()),
                extra: BTreeMap::from([("owner".into(), json!("team-a"))]),
            }],
        );
        let orig_a_text = orig_a.render();
        let path_a = bdir.join("a.first.json");
        fs::write(&path_a, &orig_a_text).unwrap();

        // Obstruct `b.second.json` with a directory so writing it fails.
        let path_b = bdir.join("b.second.json");
        fs::create_dir_all(&path_b).unwrap();

        let new_a = BaselineFile::new(
            "a.first",
            &ph,
            vec![BaselineEntry {
                fingerprint: fingerprint("a.first", &["new_item"]),
                tuple: vec!["new_item".into()],
                source_hint: Some("a.sql:2".into()),
                extra: BTreeMap::new(),
            }],
        );
        let new_b = BaselineFile::new(
            "b.second",
            &ph,
            vec![BaselineEntry {
                fingerprint: fingerprint("b.second", &["x"]),
                tuple: vec!["x".into()],
                source_hint: None,
                extra: BTreeMap::new(),
            }],
        );
        let plan = BaselinePlan {
            rules: vec![
                RulePlan {
                    rule: "a.first".into(),
                    action: PlanAction::Write,
                    existed: true,
                    added: vec![],
                    removed: vec![],
                    kept: 1,
                    file: Some(new_a.clone()),
                },
                RulePlan {
                    rule: "b.second".into(),
                    action: PlanAction::Write,
                    existed: false,
                    added: vec![],
                    removed: vec![],
                    kept: 0,
                    file: Some(new_b.clone()),
                },
            ],
        };
        let err = apply_plan(&tmp, &plan).expect_err("directory at 2nd destination must fail");
        assert!(err.to_string().contains("b.second.json"), "{err}");
        assert_eq!(
            fs::read_to_string(&path_a).unwrap(),
            orig_a_text,
            "1st baseline file must not be partially modified when 2nd fails"
        );
        // No leftover `.tmp-*` files in `siv/baselines/`.
        assert!(
            fs::read_dir(&bdir).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")),
            "no temp files left behind"
        );

        // Also verify an invalid 2nd rule name fails before touching the 1st file.
        let bad_plan = BaselinePlan {
            rules: vec![
                RulePlan {
                    rule: "a.first".into(),
                    action: PlanAction::Write,
                    existed: true,
                    added: vec![],
                    removed: vec![],
                    kept: 1,
                    file: Some(new_a),
                },
                RulePlan {
                    rule: "../escape".into(),
                    action: PlanAction::Write,
                    existed: false,
                    added: vec![],
                    removed: vec![],
                    kept: 0,
                    file: Some(new_b),
                },
            ],
        };
        assert!(apply_plan(&tmp, &bad_plan).is_err());
        assert_eq!(
            fs::read_to_string(&path_a).unwrap(),
            orig_a_text,
            "1st baseline file must remain untouched when 2nd rule path is invalid"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn plan_migrate_converts_mixed_m_and_n_directory_idempotently_preserving_historical_headers_and_git_check()
     {
        let tmp = std::env::temp_dir().join(format!("siv_migrate_mixed_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let bdir = tmp.join(BASELINE_DIR);
        fs::create_dir_all(&bdir).unwrap();

        let ph_m = params_hash(&BTreeMap::from([("column".into(), json!("tenant_id"))]));
        let ph_n = params_hash(&BTreeMap::from([("column".into(), json!("org_id"))]));
        let ph_v2 = params_hash(&BTreeMap::new());

        // 1. Homogeneous M-v1 (`main`, parameterized)
        let mut m_entries = vec![
            json!({
                "fingerprint": fingerprint_v1("r.main", &ph_m, &["tbl:a"]),
                "tuple": ["tbl:a"],
                "source_hint": "db/001.sql:4",
                "owner": "team-m"
            }),
            json!({
                "fingerprint": fingerprint_v1("r.main", &ph_m, &["tbl:b"]),
                "tuple": ["tbl:b"],
                "source_hint": "db/002.sql:9"
            }),
        ];
        m_entries.sort_by(|a, b| a["fingerprint"].as_str().cmp(&b["fingerprint"].as_str()));
        fs::write(
            bdir.join("r.main.json"),
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "rule": "r.main",
                "params_hash": ph_m,
                "entries": m_entries,
            }))
            .unwrap()
                + "\n",
        )
        .unwrap();

        // 2. Homogeneous N-v1 (interim `ed71b9b`, unparameterized)
        let mut n_entries = vec![
            json!({
                "fingerprint": fingerprint_v1_unparameterized("r.interim", &["svc:x"]),
                "tuple": ["svc:x"],
                "source_hint": "k8s/x.yaml:12",
                "ticket": "SEC-17"
            }),
            json!({
                "fingerprint": fingerprint_v1_unparameterized("r.interim", &["svc:y"]),
                "tuple": ["svc:y"]
            }),
        ];
        n_entries.sort_by(|a, b| a["fingerprint"].as_str().cmp(&b["fingerprint"].as_str()));
        fs::write(
            bdir.join("r.interim.json"),
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "rule": "r.interim",
                "params_hash": ph_n,
                "entries": n_entries,
            }))
            .unwrap()
                + "\n",
        )
        .unwrap();

        // 3. Existing v2 file in the same directory
        let v2_file = BaselineFile::new(
            "r.current",
            &ph_v2,
            vec![BaselineEntry {
                fingerprint: fingerprint("r.current", &["item:1"]),
                tuple: vec!["item:1".into()],
                source_hint: Some("app.py:3".into()),
                extra: BTreeMap::from([("note".into(), json!("keep"))]),
            }],
        );
        let v2_orig_text = v2_file.render();
        fs::write(bdir.join("r.current.json"), &v2_orig_text).unwrap();

        // Commit the mixed M-v1 + N-v1 + v2 directory as `main`.
        assert!(
            run_git(&tmp, &["init", "-q", "-b", "main"])
                .unwrap()
                .success()
        );
        assert!(
            run_git(&tmp, &["config", "user.email", "t@example.com"])
                .unwrap()
                .success()
        );
        assert!(
            run_git(&tmp, &["config", "user.name", "t"])
                .unwrap()
                .success()
        );
        assert!(run_git(&tmp, &["add", "."]).unwrap().success());
        assert!(
            run_git(&tmp, &["commit", "-q", "-m", "mixed baselines"])
                .unwrap()
                .success()
        );

        // `check_against` reads mixed M-v1 + N-v1 + v2 Git references cleanly with 0 growth.
        assert!(check_against(&tmp, "main").unwrap().is_empty());

        // Pure format conversion: no evaluation, preserves historical headers & metadata.
        let loaded = load_baselines(&tmp).unwrap();
        assert_eq!(loaded.len(), 3);
        assert!(matches!(
            plan_migrate(&loaded, Some("missing.rule")),
            Err(PlanError::UnknownRule(ref r)) if r == "missing.rule"
        ));
        let plan = plan_migrate(&loaded, None).unwrap();
        let by_rule: BTreeMap<&str, PlanAction> = plan
            .rules
            .iter()
            .map(|r| (r.rule.as_str(), r.action))
            .collect();
        assert_eq!(by_rule["r.main"], PlanAction::Write);
        assert_eq!(by_rule["r.interim"], PlanAction::Write);
        assert_eq!(by_rule["r.current"], PlanAction::Unchanged);
        for rp in &plan.rules {
            assert!(rp.added.is_empty());
            assert!(rp.removed.is_empty());
        }
        apply_plan(&tmp, &plan).unwrap();

        // Verify converted files: schema_version=2, historical params_hash preserved verbatim,
        // tuples, source_hint, and extra metadata preserved; r.current untouched.
        assert_eq!(
            fs::read_to_string(bdir.join("r.current.json")).unwrap(),
            v2_orig_text
        );
        let migrated = load_baselines(&tmp).unwrap();
        assert_eq!(migrated["r.main"].schema_version, BASELINE_SCHEMA_VERSION);
        assert_eq!(migrated["r.main"].params_hash, ph_m);
        let main_a = migrated["r.main"]
            .entries
            .iter()
            .find(|e| e.tuple == vec!["tbl:a"])
            .unwrap();
        assert_eq!(main_a.fingerprint, fingerprint("r.main", &["tbl:a"]));
        assert_eq!(main_a.source_hint.as_deref(), Some("db/001.sql:4"));
        assert_eq!(main_a.extra.get("owner"), Some(&json!("team-m")));

        assert_eq!(
            migrated["r.interim"].schema_version,
            BASELINE_SCHEMA_VERSION
        );
        assert_eq!(migrated["r.interim"].params_hash, ph_n);
        let interim_x = migrated["r.interim"]
            .entries
            .iter()
            .find(|e| e.tuple == vec!["svc:x"])
            .unwrap();
        assert_eq!(interim_x.fingerprint, fingerprint("r.interim", &["svc:x"]));
        assert_eq!(interim_x.source_hint.as_deref(), Some("k8s/x.yaml:12"));
        assert_eq!(interim_x.extra.get("ticket"), Some(&json!("SEC-17")));

        // Idempotent: second plan_migrate makes zero writes.
        let second = plan_migrate(&migrated, None).unwrap();
        assert!(
            second
                .rules
                .iter()
                .all(|r| r.action == PlanAction::Unchanged)
        );

        // `check_against` against the mixed M-v1 + N-v1 Git ref reports 0 growth.
        assert!(check_against(&tmp, "main").unwrap().is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }
}
