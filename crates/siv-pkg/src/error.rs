use siv_ir::Span;
use siv_lang::LangError;
use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, PkgError>;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PkgError {
    #[error("invalid backend '{}': executable backend '{backend}' must target an opaque rule in this package. Rule '{rule}' {reason}",path.display())]
    BackendTarget {
        path: PathBuf,
        backend: String,
        rule: String,
        reason: &'static str,
    },

    #[error(
        "retired scenario directory '{0}': move author cases into l2/scenarios/, name every failing rule with 'expect {{ rule.name: fail }}', then remove the old directory"
    )]
    LegacyScenarioDirectory(PathBuf),

    #[error("{0}")]
    ProducerBinding(String),
    #[error("invalid producer schema '{}': {detail}", path.display())]
    FactSchema { path: PathBuf, detail: String },

    #[error("I/O error reading '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("TOML parse error in '{path}': {source}")]
    Toml {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },

    #[error("{0}")]
    Lang(#[from] LangError),

    #[error("no package manifest (siv.{{ruleset,extractor,preset}}.toml) found in '{0}'")]
    NoManifest(PathBuf),

    #[error("multiple package manifests found in '{dir}': {found:?}")]
    MultipleManifests { dir: PathBuf, found: Vec<String> },

    #[error("expected '{expected}' manifest in '{dir}', found '{found}'")]
    UnexpectedPackageKind {
        dir: PathBuf,
        expected: String,
        found: String,
    },

    #[error(
        "governance declaration at {span} is only allowed in the consuming project's siv/governance.siv"
    )]
    MisplacedGovernance { span: Span },

    #[error("'{0}' must contain exactly one governance declaration")]
    InvalidGovernanceFile(PathBuf),

    #[error("'{0}': move [solver] to siv/runtime.toml. siv/deps.toml only declares dependencies")]
    MisplacedSolver(PathBuf),

    #[error("missing required project file '{0}' (run `siv init` to scaffold a project)")]
    MissingProjectFile(PathBuf),

    #[error(
        "'{path}' declares {} `{kind}` blocks ({}); combine them into a single `{kind}` block",
        .names.len(),
        format_declaration_names(.names)
    )]
    MultipleProjectDeclarations {
        path: PathBuf,
        kind: &'static str,
        names: Vec<String>,
    },

    #[error(
        "duplicate extractor identity '{package_name}': aliases {aliases:?} in {config_file} all resolve to the same extractor package name; \
         the Fact Store keys cached facts by [package].name, so running multiple aliases for one extractor would prune each other's facts. \
         Combine their `targets` under a single [extractors.<name>] entry in siv/runtime.toml (or remove the duplicate alias)"
    )]
    DuplicateExtractorIdentity {
        package_name: String,
        aliases: Vec<String>,
        config_file: &'static str,
    },

    #[error(
        "extractor '{name}' is declared under [extractors] in siv/deps.toml but has no {table} entry in siv/runtime.toml. Configure targets there or remove the dependency"
    )]
    MissingExtractorActivation { name: String, table: String },

    #[error(
        "extractor key '{key}' is defined both under [extractors] in siv/deps.toml and as a project-local extractor at '{local_path}'; \
         rename one of them so extractor lookup in siv/runtime.toml is unambiguous"
    )]
    DuplicateExtractorKey { key: String, local_path: PathBuf },

    #[error(
        "dependency '{name}' uses unsupported source (specify `path` or `git` in siv/deps.toml)"
    )]
    UnsupportedDepSource { name: String },

    #[error("path '{path}' in package manifest at '{package_dir}' escapes package directory")]
    PathEscapesPackage { package_dir: PathBuf, path: String },

    #[error("'{path}': {feature} is not supported in v1 ({hint})")]
    UnsupportedInV1 {
        path: PathBuf,
        feature: String,
        hint: String,
    },

    #[error("'{path}': extractor '{extractor}': option '{key_path}' {detail}")]
    InvalidExtractorOption {
        path: PathBuf,
        extractor: String,
        key_path: String,
        detail: String,
    },

    #[error(
        "extractor '{name}' comes from an external package ({origin}) and runs arbitrary code; \
         refusing to run it without explicit trust. Review the extractor's code, then add `trusted = true` \
         under {table} in siv/runtime.toml"
    )]
    UntrustedExtractor {
        name: String,
        origin: String,
        table: String,
    },

    #[error(
        "formal back-end '{backend_id}' in ruleset '{ruleset}' comes from an external package ({origin}) and runs arbitrary code; \
         refusing to run it without explicit trust. Review the back-end's code, then add `trusted = true` \
         under {table} in siv/runtime.toml"
    )]
    UntrustedBackend {
        ruleset: String,
        backend_id: String,
        origin: String,
        table: String,
    },

    #[error("failed fetching git dependency '{name}' from '{url}': {detail}")]
    GitFetchFailed {
        name: String,
        url: String,
        detail: String,
    },

    #[error(
        "unknown preset '{name}' imported at {span} (add it to `siv/deps.toml` under [presets])"
    )]
    UnknownPreset { name: String, span: Span },

    #[error("binder import cycle detected: {cycle}")]
    ImportCycle { cycle: String },

    #[error(
        "binder import '{pattern}' at {span} matched no files (resolved against the directory of importing file '{}'){}",
        .importing_file.display(),
        format_hint(.hint.as_deref())
    )]
    EmptyImport {
        pattern: String,
        importing_file: PathBuf,
        hint: Option<Box<str>>,
        span: Span,
    },

    #[error(
        "binder import '{pattern}' at {span} is an absolute path; local imports must be relative to the importing file"
    )]
    AbsoluteImport { pattern: String, span: Span },

    #[error("binder import '{0}' escapes its Git snapshot")]
    ImportOutsideSnapshot(PathBuf),

    #[error("{0}")]
    SnapshotDependency(String),

    #[error(
        "preset '{preset}' contains local binder import '{pattern}' at {span}; preset binders may only import other presets"
    )]
    PresetLocalImport {
        preset: String,
        pattern: String,
        span: Span,
    },

    #[error("override at {span} references unknown named binding '{target}'")]
    UnknownOverrideTarget { target: String, span: Span },

    #[error("binder conflict: {message} (first at {first}, conflicting at {second})")]
    BinderConflict {
        message: String,
        first: Span,
        second: Span,
    },
}

fn format_hint(hint: Option<&str>) -> String {
    hint.map(|h| format!("\n  hint: {h}")).unwrap_or_default()
}

fn format_declaration_names(names: &[String]) -> String {
    let listed = names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut seen = std::collections::BTreeSet::new();
    let mut dups = Vec::new();
    let mut dup_seen = std::collections::BTreeSet::new();
    for name in names {
        if !seen.insert(name.as_str()) && dup_seen.insert(name.as_str()) {
            dups.push(format!("`{name}`"));
        }
    }
    match dups.len() {
        0 => listed,
        1 => format!("{listed} — duplicate name {}", dups[0]),
        _ => format!("{listed} — duplicate names: {}", dups.join(", ")),
    }
}
