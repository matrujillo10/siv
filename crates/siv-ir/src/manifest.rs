use crate::verdict::Regime;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Kind-encoded package manifest types (ADR-009).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageKind {
    Ruleset,
    Extractor,
    Preset,
}

impl PackageKind {
    pub fn manifest_filename(&self) -> &'static str {
        match self {
            PackageKind::Ruleset => "siv.ruleset.toml",
            PackageKind::Extractor => "siv.extractor.toml",
            PackageKind::Preset => "siv.preset.toml",
        }
    }

    pub const ALL: [PackageKind; 3] = [
        PackageKind::Ruleset,
        PackageKind::Extractor,
        PackageKind::Preset,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageMeta {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulesetManifest {
    pub package: PackageMeta,
    #[serde(default)]
    pub ruleset: RulesetConfig,
    /// Optional L0/L2 sample parameter values for rules with required (no-default) parameters.
    #[serde(default)]
    pub l2: RulesetL2Config,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulesetL2Config {
    /// Map of `<rule_name> -> { <param_name>: <literal> }` used by `siv check` (L0) and
    /// `siv certify` when certifying a standalone ruleset package whose rules omit defaults.
    #[serde(default)]
    pub params: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulesetConfig {
    #[serde(default = "default_metamodel_path")]
    pub metamodel: String,
    #[serde(default)]
    pub rules: Vec<String>,
}

impl Default for RulesetConfig {
    fn default() -> Self {
        Self {
            metamodel: default_metamodel_path(),
            rules: Vec::new(),
        }
    }
}

fn default_metamodel_path() -> String {
    "metamodel.siv".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheScope {
    PerFile,
    PerTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractorManifest {
    pub package: PackageMeta,
    pub extractor: ExtractorConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractorConfig {
    /// Compare two file sets in one invocation and return explicitly paired facts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub temporal: bool,
    /// Helper files, directories and lockfiles relative to the extractor package.
    pub dependencies: Vec<String>,
    /// Path override for the required schema.siv producer contract (ADR-012).
    #[serde(default)]
    pub schema: Option<String>,
    /// Canonical entity types used for relation endpoints supplied by other producers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reference_types: Vec<String>,
    pub cache_scope: CacheScope,
    /// Optional glob patterns (e.g. `["**/*.sql"]`) scoping discovery and cache hashing (ADR-012).
    #[serde(default)]
    pub file_patterns: Vec<String>,
    #[serde(default)]
    pub command: Vec<String>,
    /// Declared extraction blind spots (TCB limitations surfaced in documentation/reports, ADR-012).
    #[serde(default)]
    pub blind_spots: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetManifest {
    pub package: PackageMeta,
    #[serde(default)]
    pub preset: PresetConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetConfig {
    #[serde(default = "default_preset_path")]
    pub entry: String,
}

impl Default for PresetConfig {
    fn default() -> Self {
        Self {
            entry: default_preset_path(),
        }
    }
}

fn default_preset_path() -> String {
    "preset.siv".to_string()
}

/// Dependency specification inside `siv/deps.toml` (ADR-009).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DepsManifest {
    #[serde(default)]
    pub rulesets: BTreeMap<String, DepSpec>,
    #[serde(default)]
    pub presets: BTreeMap<String, DepSpec>,
    #[serde(default)]
    pub extractors: BTreeMap<String, DepSpec>,
}

/// A dependency source: a local `path` or a `git` repository (optionally pinned by `rev`, scoped by
/// `subdir`). Registry (`version`) dependencies are not part of v1 and are rejected by the loader.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DepSpec {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub git: Option<String>,
    #[serde(default)]
    pub rev: Option<String>,
    #[serde(default)]
    pub subdir: Option<String>,
}

/// Project-local runtime settings inside `siv/runtime.toml` (ADR-009).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeManifest {
    /// Project default PR comparison revision. Read from the candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporal: Option<TemporalConfig>,
    /// Select a producer for unqualified raw selectors in imported binders and presets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub binding_sources: BTreeMap<String, String>,
    /// Manual producer IDs need not be portable filenames.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ingest: BTreeMap<String, IngestConfig>,
    #[serde(default)]
    pub solver: SolverRuntimeConfig,
    #[serde(default)]
    pub extractors: BTreeMap<String, ExtractorRuntimeConfig>,
    #[serde(default)]
    pub backends: BTreeMap<String, BackendRuntimeConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemporalConfig {
    pub against: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestConfig {
    /// Declared relation endpoints supplied by other producers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reference_types: Vec<String>,
    /// Relative to the project root.
    pub schema: String,
}

/// Runtime trust configuration for a Back-end (`[backends."<ruleset>/<backend_id>"]` in `siv/runtime.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendRuntimeConfig {
    /// Required (`true`) for external `formal` (subprocess) Back-ends (ADR-005).
    /// Sandboxed WASM (`programmatic`) Back-ends and in-repo `formal` Back-ends need no flag.
    #[serde(default)]
    pub trusted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SolverRuntimeConfig {
    #[serde(default = "default_solver_bin")]
    pub binary: String,
    #[serde(default = "default_scope")]
    pub default_scope: usize,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

impl SolverRuntimeConfig {
    /// Explicit relative paths select files in the verifier checkout. Bare
    /// names use PATH and absolute paths belong to the provisioned toolchain.
    pub fn project_relative_binary(&self) -> Option<&std::path::Path> {
        let path = std::path::Path::new(&self.binary);
        (path.is_relative() && path.parent().is_some_and(|p| !p.as_os_str().is_empty()))
            .then_some(path)
    }
}

impl Default for SolverRuntimeConfig {
    fn default() -> Self {
        Self {
            binary: default_solver_bin(),
            default_scope: default_scope(),
            timeout_ms: default_timeout_ms(),
        }
    }
}

fn default_solver_bin() -> String {
    "z3".to_string()
}
fn default_scope() -> usize {
    6
}
fn default_timeout_ms() -> u64 {
    10_000
}

fn default_extractor_timeout_ms() -> u64 {
    60_000
}

/// An ordinary path requires at least one match. An explicit optional
/// target still has to be accessible and inside the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ExtractorTarget {
    Path(String),
    Config {
        path: String,
        #[serde(default)]
        optional: bool,
    },
}

impl ExtractorTarget {
    pub fn path(&self) -> &str {
        match self {
            Self::Path(path) | Self::Config { path, .. } => path,
        }
    }

    pub fn optional(path: impl Into<String>) -> Self {
        Self::Config {
            path: path.into(),
            optional: true,
        }
    }

    pub fn is_optional(&self) -> bool {
        matches!(self, Self::Config { optional: true, .. })
    }
}

impl From<&str> for ExtractorTarget {
    fn from(path: &str) -> Self {
        Self::Path(path.into())
    }
}

impl From<String> for ExtractorTarget {
    fn from(path: String) -> Self {
        Self::Path(path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractorRuntimeConfig {
    #[serde(default)]
    pub targets: Vec<ExtractorTarget>,
    /// Required for Git packages, packages resolving outside the project or into its
    /// Git cache, and extractors bundled by external rulesets (ADR-012 amendment 3).
    #[serde(default)]
    pub trusted: bool,
    #[serde(default = "default_extractor_timeout_ms")]
    pub timeout_ms: u64,
    /// Address-space limit for the extractor process in MiB (`0` disables it). Defaults to the
    /// subprocess runner default (8 GiB; see `siv-process`).
    #[serde(default)]
    pub memory_limit_mb: Option<u64>,
    /// Names of parent environment variables forwarded to the extractor in addition to the
    /// runner's whitelist (`PATH`, `HOME`, `LANG`/`LC_*`, `TMPDIR`, `SIV_*`, ...).
    #[serde(default)]
    pub pass_env: Vec<String>,
    /// `[extractors.<name>.options]`: consumer-supplied, extractor-specific settings, handed to
    /// the extractor verbatim as the payload's `options` object and folded into the extractor's
    /// cache key (ADR-012 amendment 5). TOML datetimes (no JSON equivalent) and non-finite
    /// floats are rejected when the project is loaded.
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
}

impl Default for ExtractorRuntimeConfig {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            trusted: false,
            timeout_ms: default_extractor_timeout_ms(),
            memory_limit_mb: None,
            pass_env: Vec::new(),
            options: serde_json::Map::new(),
        }
    }
}

/// Per-Back-end manifest (`backend.toml`, ADR-005).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendManifest {
    pub id: String,
    pub rule: String,
    #[serde(flatten)]
    pub execution: BackendExecution,
    /// Opaque backend promises a pure function of the projected input, package
    /// bytes and explicit invocation. Omitted by default, so the backend always runs.
    #[serde(default)]
    pub cacheable: bool,
    pub regime: Regime,
    #[serde(default)]
    pub blind_spots: Vec<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Linear-memory budget, in MiB, of a `programmatic` (WASM) Back-end instance. Exceeding it
    /// is an `ERROR` (ADR-005). `None` selects the runner default (256 MiB); at most 4096.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_mb: Option<u64>,
}

/// Execution strategy of a Back-end — makes illegal field combinations unrepresentable
/// (e.g., `programmatic` always carries `entry`; `formal` always carries `command`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BackendExecution {
    Declarative,
    Programmatic {
        /// Relative `.wasm` path.
        entry: String,
    },
    Formal {
        /// Subprocess command.
        command: Vec<String>,
    },
}
