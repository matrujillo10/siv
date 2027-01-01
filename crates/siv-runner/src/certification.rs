//! Real L2 certification artifacts (ADR-007 / ADR-010).
//!
//! `siv certify` persists one artifact per certified programmatic/formal Back-end under
//! `<project>/.siv/cache/l2/<key>.json`, where `<key>` is the SHA-256 of every input the
//! certification depends on ([`CertificationInputs`]). `siv run` recomputes the key from the
//! Back-end package and rule *as they are now*, loads the file with that name, and checks its
//! format version, matching key and recorded inputs, and that its `tier` is valid for the rule
//! kind before trusting it. Absent, corrupt, inconsistent, or stale artifacts all resolve to
//! [`L2Tier::Uncertified`]. These are local cache consistency and staleness checks, not
//! cryptographic signatures against a party with write access to `.siv/cache/l2/`.

use crate::formal::FormalEnvironment;
use serde::{Deserialize, Serialize};
use siv_ir::manifest::{BackendExecution, BackendManifest};
use siv_ir::verdict::L2Tier;
use siv_lang::TypeEnv;
use siv_pkg::loader::ScenarioSuite;
use siv_process::{EnvPolicy, SubprocessError, SubprocessSpec, resolve_program};
use siv_solver::merger::MergedRule;
use siv_store::{StoreError, fingerprint_package_dir, sha256_hex};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

/// Version of the artifact format *and* of the key derivation. Bumping it invalidates every
/// existing artifact (they live under different keys).
///
/// * `1`: Back-ends received every fact of their rule's metamodels.
/// * `2`: Back-ends receive the least-privilege input computed from the rule (ADR-005
///   amendment 3). A Back-end certified on the wider v1 input was certified on a different input
///   contract, so its artifact must not carry over.
/// * `3`: bind the workspace dependency lock as well. In particular, a certification
///   from Wasmtime 27 must not transfer to Wasmtime 36 under the same SIV version.
///   Still bump this format or SIV's version for semantic changes outside the lock.
/// * `4`: Apple Silicon uses the Pulley interpreter. Keep this boundary even
///   when both SIV version and dependency lock match a native JIT build.
/// * `5` / `6`: replay all sibling subset memberships during differential
///   certification. Keep the separate Apple Silicon interpreter key.
/// * `7` / `8`: bind the actual scenario suite, scope and synthesis budget.
/// * `9` / `10`: require named failures and exercised per-rule evidence in every package.
pub const CERTIFICATION_FORMAT_VERSION: u32 =
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        10
    } else {
        9
    };

fn lock_digest() -> &'static str {
    static DIGEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DIGEST.get_or_init(|| sha256_hex(include_bytes!("../../../Cargo.lock")))
}

/// Project-relative directory holding certification artifacts.
pub const CERTIFICATION_CACHE_SUBDIR: &str = ".siv/cache/l2";

#[derive(Debug, Error)]
pub enum CertificationError {
    #[error("I/O error at '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not fingerprint Back-end package: {0}")]
    Fingerprint(#[from] StoreError),
    #[error("could not resolve Back-end executable: {0}")]
    Program(#[from] SubprocessError),
    #[error("could not serialize certification data: {0}")]
    Json(#[from] serde_json::Error),
    #[error("tier '{0}' cannot be persisted as a certification artifact")]
    NotCertifiable(L2Tier),
}

/// Kind of rule a Back-end is certified against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    Formal,
    Opaque,
}

/// The rule a Back-end is attached to, as seen by the caller (`siv certify` or `siv run`).
#[derive(Debug, Clone, Copy)]
pub enum RuleSubject<'a> {
    /// Formal rule: bound to its lowered formula, quantifier variables, `when` guard and resolved params.
    Formal(&'a MergedRule),
    /// Opaque rule: bound to its name and the metamodels it declares (it has no formula or params).
    Opaque {
        name: &'a str,
        metamodels: &'a [String],
    },
}

impl RuleSubject<'_> {
    pub fn name(&self) -> &str {
        match self {
            RuleSubject::Formal(r) => &r.name,
            RuleSubject::Opaque { name, .. } => name,
        }
    }
}

/// Single CLI policy for issuing and looking up package certificates.
pub const L2_MODELS_PER_POLARITY: usize = 6;

/// Evidence common to every custom Back-end in one package certification run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificationEvidence {
    pub scenario_digest: String,
    pub solver_scope: usize,
    pub models_per_polarity: usize,
}

impl CertificationEvidence {
    pub fn new(suite: &ScenarioSuite, solver_scope: usize, models_per_polarity: usize) -> Self {
        // Preserve source lines and filename, which affect facts and replay.
        // Keep checkout paths, mtimes, documentation and generated files out of the key.
        let files: Vec<_> = suite
            .files
            .iter()
            .map(|file| {
                (
                    file.path.file_name().unwrap_or_default().as_encoded_bytes(),
                    sha256_hex(file.source.as_bytes()),
                )
            })
            .collect();
        let encoded = serde_json::to_vec(&files).expect("scenario digest inputs always serialize");
        Self {
            scenario_digest: sha256_hex(&encoded),
            solver_scope,
            models_per_polarity,
        }
    }
}

/// Everything a certification is bound to. The artifact key is the SHA-256 of the canonical
/// JSON encoding of this struct (field order is fixed, maps are sorted), so changing any field
/// yields a different key and therefore invalidates the artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificationInputs {
    /// [`CERTIFICATION_FORMAT_VERSION`].
    pub format_version: u32,
    /// `siv` version that produced the certification (engine semantics may change between releases).
    pub siv_version: String,
    /// SHA-256 of the build's workspace Cargo.lock. No lockfile needed at runtime.
    pub lock_digest: String,
    pub evidence: CertificationEvidence,
    /// Dotted rule name the Back-end is attached to.
    pub rule: String,
    pub rule_kind: RuleKind,
    pub backend_id: String,
    /// Deterministic fingerprint of the Back-end package (manifest, module/scripts, sources).
    pub backend_fingerprint: String,
    /// SHA-256 of the canonical JSON of the rule semantics (metamodels, for-vars, formula, guard).
    pub rule_digest: String,
    /// SHA-256 of the canonical definition of every metamodel the rule declares (enums and their
    /// variants, entities and field types/optionality, subsets, relations). Extending an enum or
    /// changing a field type widens or changes the Back-end's input domain, so it invalidates.
    pub schema_digest: String,
    /// Resolved rule parameters forwarded to the Back-end (empty for opaque rules).
    pub params: BTreeMap<String, serde_json::Value>,
}

#[derive(Serialize)]
pub(crate) struct FormalRuleSemantics<'a> {
    // An ordinary rule may lower to the same formula, but it requires
    // different certification evidence. Preserve existing ordinary digests.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    is_prohibition: bool,
    metamodels: &'a [String],
    for_vars: &'a [(String, String)],
    formula: &'a siv_ir::ir::CoreFormula,
    when_guard: &'a Option<siv_ir::ir::CoreFormula>,
}

impl<'a> From<&'a MergedRule> for FormalRuleSemantics<'a> {
    fn from(rule: &'a MergedRule) -> Self {
        Self {
            is_prohibition: rule.is_prohibition,
            metamodels: &rule.metamodels,
            for_vars: &rule.for_vars,
            formula: &rule.formula,
            when_guard: &rule.when_guard,
        }
    }
}

#[derive(Serialize)]
struct OpaqueRuleSemantics<'a> {
    metamodels: &'a [String],
}

impl CertificationInputs {
    /// Computes the inputs for `manifest`'s Back-end living in `backend_dir`, attached to `subject`.
    pub fn compute(
        evidence: &CertificationEvidence,
        backend_dir: &Path,
        manifest: &BackendManifest,
        subject: RuleSubject<'_>,
        env: &TypeEnv,
    ) -> Result<Self, CertificationError> {
        Self::compute_in(evidence, backend_dir, manifest, subject, env, None)
    }

    fn compute_in(
        evidence: &CertificationEvidence,
        backend_dir: &Path,
        manifest: &BackendManifest,
        subject: RuleSubject<'_>,
        env: &TypeEnv,
        environment: Option<&FormalEnvironment<'_>>,
    ) -> Result<Self, CertificationError> {
        let metamodels: &[String] = match subject {
            RuleSubject::Formal(r) => &r.metamodels,
            RuleSubject::Opaque { metamodels, .. } => metamodels,
        };
        let schema_digest = metamodel_schema_digest(env, metamodels);
        let (rule_kind, rule_digest, params) = match subject {
            RuleSubject::Formal(r) => (
                RuleKind::Formal,
                sha256_hex(&serde_json::to_vec(&FormalRuleSemantics::from(r))?),
                r.params.clone(),
            ),
            RuleSubject::Opaque { metamodels, .. } => (
                RuleKind::Opaque,
                sha256_hex(&serde_json::to_vec(&OpaqueRuleSemantics { metamodels })?),
                BTreeMap::new(),
            ),
        };
        Ok(Self {
            format_version: CERTIFICATION_FORMAT_VERSION,
            siv_version: env!("CARGO_PKG_VERSION").to_string(),
            lock_digest: lock_digest().to_owned(),
            evidence: evidence.clone(),
            rule: subject.name().to_string(),
            rule_kind,
            backend_id: manifest.id.clone(),
            backend_fingerprint: backend_fingerprint(backend_dir, manifest, environment)?,
            rule_digest,
            schema_digest,
            params,
        })
    }

    /// SHA-256 key (lowercase hex) of the canonical JSON encoding of these inputs.
    pub fn key(&self) -> String {
        sha256_hex(&serde_json::to_vec(self).expect("CertificationInputs always serializes"))
    }
}

/// SHA-256 of a canonical, span-free text rendering of the metamodels named in `metamodels`
/// (sorted and de-duplicated). A metamodel missing from `env` is recorded as such, so it can never
/// collide with a defined one.
pub fn metamodel_schema_digest(env: &TypeEnv, metamodels: &[String]) -> String {
    use std::fmt::Write;
    let names: std::collections::BTreeSet<&str> = metamodels.iter().map(String::as_str).collect();
    let mut out = String::new();
    for name in names {
        let Some(mm) = env.metamodels.get(name) else {
            let _ = writeln!(out, "metamodel {name} <undefined>");
            continue;
        };
        let _ = writeln!(out, "metamodel {}", mm.name);
        for e in mm.enums.values() {
            let variants: Vec<&str> = e.variants.iter().map(String::as_str).collect();
            let _ = writeln!(out, "enum {} = {}", e.canonical, variants.join("|"));
        }
        for ent in mm.entities.values() {
            let _ = writeln!(out, "entity {}", ent.canonical);
            for (field, info) in &ent.fields {
                let opt = if info.optional { "?" } else { "" };
                let _ = writeln!(out, "  field {field}{opt}: {}", info.ty);
            }
        }
        for sub in mm.subsets.values() {
            let _ = writeln!(out, "subset {} of {}", sub.canonical, sub.parent);
        }
        // Include relations owned by `name` even when declared in another metamodel
        // (matching `InputScope` in `backend_input.rs`), plus any relation declared inside `mm`.
        let mut relations: Vec<String> = env
            .metamodels
            .values()
            .flat_map(|m| {
                m.relations.iter().filter(|r| {
                    let owner = r.canonical.split('.').next().unwrap_or_default();
                    m.name == name || owner == name
                })
            })
            .map(|r| {
                format!(
                    "relation {} on {} ({})",
                    r.canonical,
                    r.receiver,
                    r.params.join(", ")
                )
            })
            .collect();
        relations.sort();
        relations.dedup();
        for r in relations {
            let _ = writeln!(out, "{r}");
        }
    }
    sha256_hex(out.as_bytes())
}

/// Package fingerprint of a Back-end: every file in its directory (excluding build caches and
/// fixtures, see [`fingerprint_package_dir`]) plus the module / scripts / `PATH`-resolved
/// executable its manifest references, even when they live outside the package.
fn backend_fingerprint(
    backend_dir: &Path,
    manifest: &BackendManifest,
    environment: Option<&FormalEnvironment<'_>>,
) -> Result<String, CertificationError> {
    if let (Some(environment), BackendExecution::Formal { command }) =
        (environment, &manifest.execution)
        && let Some((program, args)) = command.split_first()
    {
        // Match the ordinary certification fingerprint for a PATH alias
        // (e.g. python3). Preserve the invocation path for execution.
        let resolved = environment.resolve_verifier_program(backend_dir, program)?;
        let referenced: Vec<_> = std::iter::once(resolved.canonicalize().unwrap_or(resolved))
            .chain(
                args.iter()
                    .filter_map(|arg| environment.verifier_file(backend_dir, arg)),
            )
            .collect();
        // The verifier resolves file inputs canonically. The loaded package
        // can still contain a lexical `siv/../checks` component. Compare the
        // paths in the same form so a packaged input is counted only once.
        let canonical = backend_dir.canonicalize();
        return Ok(fingerprint_package_dir(
            canonical.as_deref().unwrap_or(backend_dir),
            &referenced,
        )?);
    }
    backend_fingerprint_with_env(backend_dir, manifest, &EnvPolicy::default())
}

fn backend_fingerprint_with_env(
    backend_dir: &Path,
    manifest: &BackendManifest,
    env_policy: &EnvPolicy,
) -> Result<String, CertificationError> {
    let referenced: Vec<PathBuf> = match &manifest.execution {
        BackendExecution::Declarative => Vec::new(),
        BackendExecution::Programmatic { entry } => vec![backend_dir.join(entry)],
        // Resolve a bare `command[0]` through `PATH` (same lookup as `run_subprocess`), and
        // fingerprint every file argument (relative to the package or absolute) so upgrading a
        // `PATH`-resolved checker (e.g. `z3`) or editing an external script invalidates the key.
        BackendExecution::Formal { command } => command
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let p = Path::new(a.as_str());
                if p.is_absolute() {
                    return p.to_path_buf();
                }
                let is_bare_name = {
                    let mut comps = p.components();
                    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
                };
                if i == 0 && is_bare_name {
                    let spec = SubprocessSpec::new(a.as_str(), Vec::<std::ffi::OsString>::new())
                        .env(env_policy.clone());
                    if let Ok(resolved) = resolve_program(&spec) {
                        return resolved.canonicalize().unwrap_or(resolved);
                    }
                }
                backend_dir.join(p)
            })
            .collect(),
    };
    Ok(fingerprint_package_dir(backend_dir, &referenced)?)
}

/// Persisted certification (`<project>/.siv/cache/l2/<key>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificationArtifact {
    pub format_version: u32,
    /// Must equal both the file stem and `inputs.key()`.
    pub key: String,
    /// Certified tier (`empirical` | `differential` | `formal_verified`).
    pub tier: L2Tier,
    pub inputs: CertificationInputs,
}

/// Tiers that a custom Back-end can earn through `siv certify`.
pub fn is_certifiable_tier(tier: L2Tier) -> bool {
    matches!(
        tier,
        L2Tier::Empirical | L2Tier::Differential | L2Tier::FormalVerified
    )
}

/// Tiers that a custom Back-end can earn through `siv certify` for a given [`RuleKind`].
/// Opaque rules have no formal oracle, so they may only earn [`L2Tier::Empirical`].
fn is_tier_valid_for_rule_kind(tier: L2Tier, rule_kind: RuleKind) -> bool {
    match rule_kind {
        RuleKind::Formal => is_certifiable_tier(tier),
        RuleKind::Opaque => tier == L2Tier::Empirical,
    }
}

impl CertificationArtifact {
    pub fn new(inputs: CertificationInputs, tier: L2Tier) -> Result<Self, CertificationError> {
        if !is_tier_valid_for_rule_kind(tier, inputs.rule_kind) {
            return Err(CertificationError::NotCertifiable(tier));
        }
        Ok(Self {
            format_version: CERTIFICATION_FORMAT_VERSION,
            key: inputs.key(),
            tier,
            inputs,
        })
    }
}

pub fn artifact_dir(project_root: &Path) -> PathBuf {
    project_root.join(CERTIFICATION_CACHE_SUBDIR)
}

pub fn artifact_path(project_root: &Path, key: &str) -> PathBuf {
    artifact_dir(project_root).join(format!("{key}.json"))
}

/// Writes `artifact` atomically (unique temp file + rename) as pretty JSON and returns its path.
pub fn write_artifact(
    project_root: &Path,
    artifact: &CertificationArtifact,
) -> Result<PathBuf, CertificationError> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = artifact_dir(project_root);
    fs::create_dir_all(&dir).map_err(|source| CertificationError::Io {
        path: dir.clone(),
        source,
    })?;
    let path = artifact_path(project_root, &artifact.key);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        "{}.{}.{seq}.json.tmp",
        artifact.key,
        std::process::id()
    ));
    let mut body = serde_json::to_string_pretty(artifact)?;
    body.push('\n');
    if let Err(source) = fs::write(&tmp, body) {
        let _ = fs::remove_file(&tmp);
        return Err(CertificationError::Io { path: tmp, source });
    }
    if let Err(source) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(CertificationError::Io { path, source });
    }
    Ok(path)
}

/// Removes the artifact stored under `key`, if any (used when re-certification fails).
/// Returns whether a file was removed.
pub fn revoke_artifact(project_root: &Path, key: &str) -> Result<bool, CertificationError> {
    let path = artifact_path(project_root, key);
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CertificationError::Io { path, source }),
    }
}

/// Tier a Back-end is entitled to right now, plus an optional diagnostic for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierResolution {
    pub tier: L2Tier,
    /// Set when an artifact exists but fails local consistency validation (corrupt, mismatched, unreadable).
    pub warning: Option<String>,
}

impl TierResolution {
    pub(crate) fn uncertified(warning: Option<String>) -> Self {
        Self {
            tier: L2Tier::Uncertified,
            warning,
        }
    }
}

/// Resolves the L2 tier of a Back-end for `siv run`:
/// - `declarative` Back-ends are exact by construction (`declarative_exact`), no artifact needed;
/// - programmatic/formal Back-ends are `uncertified` unless `<project>/.siv/cache/l2/<key>.json`
///   exists for the key recomputed from the current package + rule and passes local consistency
///   checks (format version, matching key and inputs, valid tier for the rule kind). Note that
///   this cache is not cryptographically signed.
pub fn resolve_backend_tier(
    evidence: &CertificationEvidence,
    project_root: &Path,
    backend_dir: &Path,
    manifest: &BackendManifest,
    subject: RuleSubject<'_>,
    env: &TypeEnv,
) -> TierResolution {
    resolve_backend_tier_in(
        evidence,
        project_root,
        backend_dir,
        manifest,
        subject,
        env,
        None,
    )
}

pub(crate) fn resolve_backend_tier_in(
    evidence: &CertificationEvidence,
    project_root: &Path,
    backend_dir: &Path,
    manifest: &BackendManifest,
    subject: RuleSubject<'_>,
    env: &TypeEnv,
    environment: Option<&FormalEnvironment<'_>>,
) -> TierResolution {
    if matches!(manifest.execution, BackendExecution::Declarative) {
        return TierResolution {
            tier: L2Tier::DeclarativeExact,
            warning: None,
        };
    }
    let inputs = match CertificationInputs::compute_in(
        evidence,
        backend_dir,
        manifest,
        subject,
        env,
        environment,
    ) {
        Ok(i) => i,
        Err(e) => {
            return TierResolution::uncertified(Some(format!(
                "cannot compute L2 certification key for Back-end '{}': {e}",
                manifest.id
            )));
        }
    };
    resolve_artifact(project_root, manifest, inputs)
}

pub(crate) fn resolve_artifact(
    project_root: &Path,
    manifest: &BackendManifest,
    inputs: CertificationInputs,
) -> TierResolution {
    let key = inputs.key();
    let path = artifact_path(project_root, &key);
    let raw = match fs::read_to_string(&path) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return TierResolution::uncertified(None),
        Err(e) => {
            return TierResolution::uncertified(Some(format!(
                "cannot read L2 certification artifact '{}': {e}",
                path.display()
            )));
        }
    };
    let invalid = |why: &str| {
        TierResolution::uncertified(Some(format!(
            "ignoring invalid L2 certification artifact '{}' for Back-end '{}': {why} (re-run `siv certify`)",
            path.display(),
            manifest.id
        )))
    };
    let artifact: CertificationArtifact = match serde_json::from_str(&raw) {
        Ok(a) => a,
        Err(e) => return invalid(&format!("corrupt JSON: {e}")),
    };
    if artifact.format_version != CERTIFICATION_FORMAT_VERSION {
        return invalid(&format!(
            "unsupported format_version {}",
            artifact.format_version
        ));
    }
    if artifact.key != key || artifact.inputs.key() != key {
        return invalid("key does not match its recorded inputs");
    }
    if artifact.inputs != inputs {
        return invalid("recorded inputs do not match the current Back-end and rule");
    }
    if !is_certifiable_tier(artifact.tier) {
        return invalid(&format!(
            "tier '{}' is not a certifiable tier",
            artifact.tier
        ));
    }
    if !is_tier_valid_for_rule_kind(artifact.tier, inputs.rule_kind) {
        return invalid(&format!(
            "tier '{}' is not valid for an opaque rule (only '{}' is allowed)",
            artifact.tier,
            L2Tier::Empirical
        ));
    }
    TierResolution {
        tier: artifact.tier,
        warning: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siv_ir::ir::CoreFormula;
    use siv_ir::verdict::Regime;

    fn evidence() -> CertificationEvidence {
        CertificationEvidence::new(&ScenarioSuite::default(), 6, L2_MODELS_PER_POLARITY)
    }

    fn env() -> TypeEnv {
        TypeEnv::default()
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("siv_cert_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn manifest() -> BackendManifest {
        BackendManifest {
            cacheable: false,
            id: "b1".into(),
            rule: "pkg.r".into(),
            execution: BackendExecution::Programmatic {
                entry: "m.wasm".into(),
            },
            regime: Regime::ExactStatic,
            blind_spots: Vec::new(),
            timeout_ms: 1000,
            memory_limit_mb: None,
        }
    }

    fn rule(formula: CoreFormula, params: &[(&str, i64)]) -> MergedRule {
        MergedRule {
            name: "pkg.r".into(),
            metamodels: vec!["M".into()],
            formula,
            is_prohibition: false,
            for_vars: vec![("i".into(), "M.Item".into())],
            when_guard: None,
            exception_indices: Vec::new(),
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
                .collect(),
        }
    }

    fn backend_dir(name: &str) -> PathBuf {
        let d = tmp(name);
        fs::write(d.join("m.wasm"), b"module-v1").unwrap();
        fs::write(d.join("backend.toml"), b"id = \"b1\"").unwrap();
        d
    }

    #[test]
    fn evidence_binds_the_snapshot_and_policy_without_checkout_noise() {
        let a = tmp("suite_a");
        let b = tmp("suite_b");
        let suite = |root: &Path| ScenarioSuite::load(root).unwrap();
        let digest = |root: &Path| CertificationEvidence::new(&suite(root), 3, 4);
        let read = |root: &Path, file: &str| root.join("l2/scenarios").join(file);
        for root in [&a, &b] {
            fs::create_dir_all(root.join("l2/scenarios")).unwrap();
        }
        let source = "scenario ok on M expect pass {}";
        for name in ["a.siv", "b.siv"] {
            fs::write(read(&a, name), source).unwrap();
        }
        for name in ["b.siv", "a.siv"] {
            fs::write(read(&b, name), source).unwrap();
        }
        fs::write(read(&b, "notes.md"), "not a scenario").unwrap();
        let original = digest(&a);
        assert_eq!(original, digest(&b));
        assert_ne!(original, CertificationEvidence::new(&suite(&a), 4, 4));
        assert_ne!(original, CertificationEvidence::new(&suite(&a), 3, 3));

        let tested = suite(&a);
        fs::write(read(&a, "a.siv"), "changed after discovery").unwrap();
        assert!(tested.files[0].parse().is_ok());
        assert_eq!(original, CertificationEvidence::new(&tested, 3, 4));
        assert_ne!(original, digest(&a));

        fs::rename(read(&b, "b.siv"), read(&b, "renamed.siv")).unwrap();
        assert_ne!(original, digest(&b));
    }

    #[test]
    fn key_is_deterministic_and_location_independent() {
        let (a, b) = (backend_dir("det_a"), backend_dir("det_b"));
        let r = rule(CoreFormula::BoolLit(true), &[("floor", 1)]);
        let ka = CertificationInputs::compute(
            &evidence(),
            &a,
            &manifest(),
            RuleSubject::Formal(&r),
            &env(),
        )
        .unwrap()
        .key();
        assert_eq!(ka.len(), 64);
        assert_eq!(
            ka,
            CertificationInputs::compute(
                &evidence(),
                &a,
                &manifest(),
                RuleSubject::Formal(&r),
                &env()
            )
            .unwrap()
            .key()
        );
        assert_eq!(
            ka,
            CertificationInputs::compute(
                &evidence(),
                &b,
                &manifest(),
                RuleSubject::Formal(&r),
                &env()
            )
            .unwrap()
            .key()
        );
    }

    #[test]
    fn key_depends_on_the_canonical_rule_only() {
        use siv_ir::ir::{CoreCmpOp, CoreLit, CoreTerm};
        let d = backend_dir("spans");
        let enum_cmp = |enum_canonical: &str, variant: &str| CoreFormula::Cmp {
            op: CoreCmpOp::Eq,
            left: CoreTerm::Attr {
                var: "i".into(),
                field: "tier".into(),
            },
            right: CoreTerm::Literal(CoreLit::Enum {
                enum_canonical: enum_canonical.into(),
                variant: variant.into(),
            }),
        };
        let key = |f: CoreFormula| {
            CertificationInputs::compute(
                &evidence(),
                &d,
                &manifest(),
                RuleSubject::Formal(&rule(f, &[])),
                &env(),
            )
            .unwrap()
            .key()
        };
        let here = key(enum_cmp("M.Tier", "Gold"));
        assert_eq!(here, key(enum_cmp("M.Tier", "Gold")));
        assert_ne!(
            here,
            key(enum_cmp("M.Tier", "Silver")),
            "changing the enum literal must invalidate"
        );
        assert_ne!(
            here,
            key(enum_cmp("N.Tier", "Gold")),
            "the same variant of a different enum is a different literal"
        );
        // The hashed semantics carry no source positions: the canonical IR has no spans.
        let json = serde_json::to_string(&enum_cmp("M.Tier", "Gold")).unwrap();
        assert!(!json.contains("span"), "{json}");
    }

    fn env_with_tier_enum(variants: &[&str], optional_v: bool) -> TypeEnv {
        use siv_ir::ast::PrimType;
        use siv_lang::typecheck::{EntityInfo, EnumInfo, FieldInfo, MetamodelInfo, Ty};
        let mut env = TypeEnv::default();
        let mut fields = BTreeMap::new();
        fields.insert(
            "v".to_string(),
            FieldInfo {
                ty: Ty::Prim(PrimType::Int),
                optional: optional_v,
            },
        );
        fields.insert(
            "tier".to_string(),
            FieldInfo {
                ty: Ty::Enum("M.Tier".into()),
                optional: false,
            },
        );
        env.metamodels.insert(
            "M".into(),
            MetamodelInfo {
                name: "M".into(),
                enums: [(
                    "Tier".to_string(),
                    EnumInfo {
                        canonical: "M.Tier".into(),
                        variants: variants.iter().map(|v| v.to_string()).collect(),
                    },
                )]
                .into_iter()
                .collect(),
                entities: [(
                    "Item".to_string(),
                    EntityInfo {
                        canonical: "M.Item".into(),
                        fields,
                    },
                )]
                .into_iter()
                .collect(),
                subsets: BTreeMap::new(),
                relations: Vec::new(),
            },
        );
        env
    }

    #[test]
    fn key_changes_when_a_declared_metamodel_changes() {
        let d = backend_dir("schema");
        let r = rule(CoreFormula::BoolLit(true), &[]);
        let key = |env: &TypeEnv| {
            CertificationInputs::compute(&evidence(), &d, &manifest(), RuleSubject::Formal(&r), env)
                .unwrap()
                .key()
        };
        let base = key(&env_with_tier_enum(&["Gold", "Silver"], false));
        assert_eq!(base, key(&env_with_tier_enum(&["Silver", "Gold"], false)));
        assert_ne!(
            base,
            key(&env_with_tier_enum(&["Gold", "Silver", "Bronze"], false)),
            "extending an enum widens the input domain and must invalidate"
        );
        assert_ne!(
            base,
            key(&env_with_tier_enum(&["Gold", "Silver"], true)),
            "making a field optional must invalidate"
        );
        assert_ne!(base, key(&TypeEnv::default()), "undefined metamodel");
        // Metamodels the rule does not declare are irrelevant.
        let mut other = env_with_tier_enum(&["Gold", "Silver"], false);
        let mut unrelated = other.metamodels["M"].clone();
        unrelated.name = "Other".into();
        other.metamodels.insert("Other".into(), unrelated);
        assert_eq!(base, key(&other));
    }

    #[test]
    fn formal_command_files_outside_the_package_are_fingerprinted() {
        let d = backend_dir("abs_cmd");
        let outside = tmp("abs_cmd_outside").join("check.py");
        fs::write(&outside, b"print('v1')").unwrap();
        let mut m = manifest();
        m.execution = BackendExecution::Formal {
            command: vec!["python3".into(), outside.to_string_lossy().into_owned()],
        };
        let r = rule(CoreFormula::BoolLit(true), &[]);
        let key = || {
            CertificationInputs::compute(&evidence(), &d, &m, RuleSubject::Formal(&r), &env())
                .unwrap()
                .key()
        };
        let before = key();
        fs::write(&outside, b"print('v2')").unwrap();
        assert_ne!(
            before,
            key(),
            "editing an absolute-path checker must invalidate"
        );
    }

    #[test]
    fn key_changes_with_every_bound_input() {
        let d = backend_dir("inval");
        let r = rule(CoreFormula::BoolLit(true), &[("floor", 1)]);
        let base = CertificationInputs::compute(
            &evidence(),
            &d,
            &manifest(),
            RuleSubject::Formal(&r),
            &env(),
        )
        .unwrap();
        let base_key = base.key();

        let mut prohibition = r.clone();
        prohibition.is_prohibition = true;
        assert_ne!(
            CertificationInputs::compute(
                &evidence(),
                &d,
                &manifest(),
                RuleSubject::Formal(&prohibition),
                &env()
            )
            .unwrap()
            .key(),
            base_key,
            "a changed prohibition declaration must invalidate"
        );

        // Backend module edit
        fs::write(d.join("m.wasm"), b"module-v2").unwrap();
        let k = CertificationInputs::compute(
            &evidence(),
            &d,
            &manifest(),
            RuleSubject::Formal(&r),
            &env(),
        )
        .unwrap()
        .key();
        assert_ne!(k, base_key, "module edit must invalidate");
        fs::write(d.join("m.wasm"), b"module-v1").unwrap();

        // Extra file in the package
        fs::write(d.join("helper.py"), b"x").unwrap();
        assert_ne!(
            CertificationInputs::compute(
                &evidence(),
                &d,
                &manifest(),
                RuleSubject::Formal(&r),
                &env()
            )
            .unwrap()
            .key(),
            base_key,
            "added helper file must invalidate"
        );
        fs::remove_file(d.join("helper.py")).unwrap();

        // Formula edit
        let r2 = rule(CoreFormula::BoolLit(false), &[("floor", 1)]);
        assert_ne!(
            CertificationInputs::compute(
                &evidence(),
                &d,
                &manifest(),
                RuleSubject::Formal(&r2),
                &env()
            )
            .unwrap()
            .key(),
            base_key,
            "formula edit must invalidate"
        );
        // Param override
        let r3 = rule(CoreFormula::BoolLit(true), &[("floor", 2)]);
        assert_ne!(
            CertificationInputs::compute(
                &evidence(),
                &d,
                &manifest(),
                RuleSubject::Formal(&r3),
                &env()
            )
            .unwrap()
            .key(),
            base_key,
            "param change must invalidate"
        );
        // Rule name
        let mut r4 = r.clone();
        r4.name = "pkg.other".into();
        assert_ne!(
            CertificationInputs::compute(
                &evidence(),
                &d,
                &manifest(),
                RuleSubject::Formal(&r4),
                &env()
            )
            .unwrap()
            .key(),
            base_key,
            "rule rename must invalidate"
        );
        // Backend id
        let mut m2 = manifest();
        m2.id = "b2".into();
        assert_ne!(
            CertificationInputs::compute(&evidence(), &d, &m2, RuleSubject::Formal(&r), &env())
                .unwrap()
                .key(),
            base_key,
            "backend id must invalidate"
        );
        // siv version / format version
        let mut v = base.clone();
        v.siv_version = "999.0.0".into();
        assert_ne!(v.key(), base_key);
        let mut f = base.clone();
        f.format_version += 1;
        assert_ne!(f.key(), base_key);
        // Rule kind: same name as opaque rule is a different subject
        let mms = vec!["M".to_string()];
        let opaque = CertificationInputs::compute(
            &evidence(),
            &d,
            &manifest(),
            RuleSubject::Opaque {
                name: "pkg.r",
                metamodels: &mms,
            },
            &env(),
        )
        .unwrap();
        assert_ne!(opaque.key(), base_key);
        assert_eq!(opaque.rule_kind, RuleKind::Opaque);
    }

    #[test]
    fn resolve_is_uncertified_until_artifact_then_invalidated_by_edit() {
        let proj = tmp("proj_resolve");
        let d = backend_dir("resolve");
        let r = rule(CoreFormula::BoolLit(true), &[]);
        let subject = RuleSubject::Formal(&r);
        let resolve = || resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());

        assert_eq!(
            resolve(),
            TierResolution {
                tier: L2Tier::Uncertified,
                warning: None
            }
        );

        let inputs =
            CertificationInputs::compute(&evidence(), &d, &manifest(), subject, &env()).unwrap();
        let art = CertificationArtifact::new(inputs.clone(), L2Tier::Differential).unwrap();
        let path = write_artifact(&proj, &art).unwrap();
        assert_eq!(path, artifact_path(&proj, &inputs.key()));
        assert_eq!(resolve().tier, L2Tier::Differential);
        assert!(resolve().warning.is_none());

        // Editing the backend yields a different key: back to uncertified (stale file ignored silently).
        fs::write(d.join("m.wasm"), b"module-v2").unwrap();
        assert_eq!(resolve().tier, L2Tier::Uncertified);
        assert!(resolve().warning.is_none());
        fs::write(d.join("m.wasm"), b"module-v1").unwrap();
        assert_eq!(resolve().tier, L2Tier::Differential);

        // Revocation
        assert!(revoke_artifact(&proj, &inputs.key()).unwrap());
        assert!(!revoke_artifact(&proj, &inputs.key()).unwrap());
        assert_eq!(resolve().tier, L2Tier::Uncertified);
    }

    /// An artifact certified under format v1 (metamodel-wide Back-end input) was certified on a
    /// different input contract than today's least-privilege input: it must not be accepted.
    #[test]
    fn artifacts_of_the_v1_input_contract_are_not_accepted() {
        let proj = tmp("proj_v1");
        let d = backend_dir("v1");
        let r = rule(CoreFormula::BoolLit(true), &[]);
        let subject = RuleSubject::Formal(&r);
        let mut v1 =
            CertificationInputs::compute(&evidence(), &d, &manifest(), subject, &env()).unwrap();
        v1.format_version = 1;
        let mut art = CertificationArtifact::new(v1.clone(), L2Tier::Differential).unwrap();
        art.format_version = 1;
        art.key = v1.key();
        write_artifact(&proj, &art).unwrap();

        let res = resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());
        assert_eq!(res.tier, L2Tier::Uncertified);
    }

    #[test]
    fn old_engine_or_different_dependency_lock_requires_recertification() {
        let proj = tmp("proj_engine");
        let d = backend_dir("engine");
        let r = rule(CoreFormula::BoolLit(true), &[]);
        let subject = RuleSubject::Formal(&r);
        let inputs =
            CertificationInputs::compute(&evidence(), &d, &manifest(), subject, &env()).unwrap();
        let resolve = || resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());
        let current = artifact_path(&proj, &inputs.key());
        let mut other = inputs.clone();
        other.lock_digest = sha256_hex(b"different dependency resolution");
        assert_ne!(other.key(), inputs.key());
        let art = CertificationArtifact::new(other, L2Tier::Differential).unwrap();
        let path = write_artifact(&proj, &art).unwrap();
        assert_eq!(resolve().tier, L2Tier::Uncertified);
        fs::copy(path, &current).unwrap();
        assert_eq!(resolve().tier, L2Tier::Uncertified);
        // Even a v2 artifact moved to the new name must not confer a tier.
        let mut legacy = serde_json::to_value(&art).unwrap();
        legacy["format_version"] = 2.into();
        legacy["inputs"]["format_version"] = 2.into();
        legacy["inputs"]
            .as_object_mut()
            .unwrap()
            .remove("lock_digest");
        fs::write(&current, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(resolve().tier, L2Tier::Uncertified);
        let valid = CertificationArtifact::new(inputs, L2Tier::Differential).unwrap();
        write_artifact(&proj, &valid).unwrap();
        assert_eq!(resolve().tier, L2Tier::Differential);
    }

    #[test]
    fn corrupt_or_tampered_artifacts_are_uncertified_with_warning() {
        let proj = tmp("proj_tamper");
        let d = backend_dir("tamper");
        let r = rule(CoreFormula::BoolLit(true), &[]);
        let subject = RuleSubject::Formal(&r);
        let inputs =
            CertificationInputs::compute(&evidence(), &d, &manifest(), subject, &env()).unwrap();
        let key = inputs.key();
        let path = artifact_path(&proj, &key);
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        // Corrupt JSON
        fs::write(&path, "{ not json").unwrap();
        let res = resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());
        assert_eq!(res.tier, L2Tier::Uncertified);
        assert!(res.warning.unwrap().contains("corrupt JSON"));

        // Artifact copied from another key (wrong key field)
        let mut other = inputs.clone();
        other.rule = "pkg.other".into();
        let mut forged = CertificationArtifact::new(other, L2Tier::FormalVerified).unwrap();
        fs::write(&path, serde_json::to_string(&forged).unwrap()).unwrap();
        let res = resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());
        assert_eq!(res.tier, L2Tier::Uncertified);
        assert!(res.warning.unwrap().contains("key does not match"));

        // Inputs tampered but key rewritten to match the file name
        forged.key = key.clone();
        fs::write(&path, serde_json::to_string(&forged).unwrap()).unwrap();
        let res = resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());
        assert_eq!(res.tier, L2Tier::Uncertified);
        assert!(res.warning.is_some());

        // Valid inputs but a non-certifiable tier written by hand
        let mut bogus = CertificationArtifact::new(inputs.clone(), L2Tier::Empirical).unwrap();
        bogus.tier = L2Tier::DeclarativeExact;
        fs::write(&path, serde_json::to_string(&bogus).unwrap()).unwrap();
        let res = resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());
        assert_eq!(res.tier, L2Tier::Uncertified);
        assert!(res.warning.unwrap().contains("not a certifiable tier"));

        // Unsupported format version
        let mut future = CertificationArtifact::new(inputs, L2Tier::Empirical).unwrap();
        future.format_version = 99;
        fs::write(&path, serde_json::to_string(&future).unwrap()).unwrap();
        let res = resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());
        assert!(res.warning.unwrap().contains("format_version"));
    }

    #[test]
    fn declarative_backends_are_intrinsically_exact_and_uncertifiable_tiers_rejected() {
        let proj = tmp("proj_decl");
        let d = tmp("decl");
        let mut m = manifest();
        m.execution = BackendExecution::Declarative;
        let r = rule(CoreFormula::BoolLit(true), &[]);
        let res = resolve_backend_tier(&evidence(), &proj, &d, &m, RuleSubject::Formal(&r), &env());
        assert_eq!(res.tier, L2Tier::DeclarativeExact);

        let inputs =
            CertificationInputs::compute(&evidence(), &d, &m, RuleSubject::Formal(&r), &env())
                .unwrap();
        for t in [L2Tier::Uncertified, L2Tier::DeclarativeExact] {
            assert!(matches!(
                CertificationArtifact::new(inputs.clone(), t),
                Err(CertificationError::NotCertifiable(_))
            ));
        }
    }

    #[test]
    fn artifact_json_schema_is_stable() {
        let d = backend_dir("artifact_schema");
        let r = rule(CoreFormula::BoolLit(true), &[("floor", 7)]);
        let inputs = CertificationInputs::compute(
            &evidence(),
            &d,
            &manifest(),
            RuleSubject::Formal(&r),
            &env(),
        )
        .unwrap();
        let art = CertificationArtifact::new(inputs, L2Tier::Empirical).unwrap();
        let v = serde_json::to_value(&art).unwrap();
        assert_eq!(v["format_version"], CERTIFICATION_FORMAT_VERSION);
        assert_eq!(v["inputs"]["lock_digest"], lock_digest());
        assert_eq!(lock_digest().len(), 64);
        assert_eq!(v["tier"], "empirical");
        assert_eq!(v["key"].as_str().unwrap().len(), 64);
        for f in [
            "format_version",
            "siv_version",
            "evidence",
            "rule",
            "rule_kind",
            "backend_id",
            "backend_fingerprint",
            "rule_digest",
            "params",
        ] {
            assert!(v["inputs"].get(f).is_some(), "inputs.{f} missing");
        }
        assert_eq!(v["inputs"]["rule_kind"], "formal");
        assert_eq!(v["inputs"]["params"]["floor"], 7);
    }

    #[test]
    fn path_resolved_formal_binary_upgrade_invalidates_fingerprint() {
        let d = backend_dir("path_bin");
        let bin_dir = tmp("path_bin_dir");
        let exe = bin_dir.join("siv-fake-checker");
        fs::write(&exe, b"#!/bin/sh\necho v1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&exe).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&exe, perms).unwrap();
        }
        let mut m = manifest();
        m.execution = BackendExecution::Formal {
            command: vec!["siv-fake-checker".into()],
        };
        let env_policy = EnvPolicy::default().set("PATH", &bin_dir);
        let before = backend_fingerprint_with_env(&d, &m, &env_policy).unwrap();
        assert_eq!(
            before,
            backend_fingerprint_with_env(&d, &m, &env_policy).unwrap()
        );
        // Updating the executable resolved via PATH must change the fingerprint.
        fs::write(&exe, b"#!/bin/sh\necho v2\n").unwrap();
        let after = backend_fingerprint_with_env(&d, &m, &env_policy).unwrap();
        assert_ne!(
            before, after,
            "upgrading a PATH-resolved formal binary must invalidate certification"
        );
    }

    #[test]
    fn opaque_rule_rejects_differential_and_formal_verified_tiers() {
        let proj = tmp("proj_opaque_tier");
        let d = backend_dir("opaque_tier");
        let mms = vec!["M".to_string()];
        let subject = RuleSubject::Opaque {
            name: "pkg.op",
            metamodels: &mms,
        };
        let inputs =
            CertificationInputs::compute(&evidence(), &d, &manifest(), subject, &env()).unwrap();
        assert_eq!(inputs.rule_kind, RuleKind::Opaque);

        for forbidden in [L2Tier::Differential, L2Tier::FormalVerified] {
            assert!(matches!(
                CertificationArtifact::new(inputs.clone(), forbidden),
                Err(CertificationError::NotCertifiable(_))
            ));
            let mut forged = CertificationArtifact::new(inputs.clone(), L2Tier::Empirical).unwrap();
            forged.tier = forbidden;
            write_artifact(&proj, &forged).unwrap();
            let res = resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());
            assert_eq!(res.tier, L2Tier::Uncertified);
            assert!(
                res.warning
                    .as_deref()
                    .is_some_and(|w| w.contains("not valid for an opaque rule")),
                "unexpected warning for {forbidden}: {:?}",
                res.warning
            );
        }

        // Empirical remains valid for opaque rules.
        let ok = CertificationArtifact::new(inputs, L2Tier::Empirical).unwrap();
        write_artifact(&proj, &ok).unwrap();
        let res = resolve_backend_tier(&evidence(), &proj, &d, &manifest(), subject, &env());
        assert_eq!(res.tier, L2Tier::Empirical);
        assert!(res.warning.is_none());
    }

    #[test]
    fn cross_metamodel_relation_invalidates_owner_schema_digest() {
        use siv_lang::typecheck::RelationInfo;
        let mut base_env = env_with_tier_enum(&["Gold", "Silver"], false);
        let mut other_mm = base_env.metamodels["M"].clone();
        other_mm.name = "Other".into();
        other_mm.relations = Vec::new();
        base_env.metamodels.insert("Other".into(), other_mm);
        let mms = vec!["M".to_string()];
        let d_before = metamodel_schema_digest(&base_env, &mms);

        base_env
            .metamodels
            .get_mut("Other")
            .unwrap()
            .relations
            .push(RelationInfo {
                name: "links".into(),
                canonical: "M.links".into(),
                receiver: "M.Item".into(),
                params: vec!["Other.Item".into()],
            });
        let d_after = metamodel_schema_digest(&base_env, &mms);
        assert_ne!(
            d_before, d_after,
            "adding a cross-metamodel relation owned by M must change M's schema digest"
        );
    }
}
