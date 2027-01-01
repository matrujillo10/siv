mod temporal;
pub use temporal::{EntityPair, PreparedTemporal, TemporalScope};

use crate::error::{Result, StoreError};
use crate::fingerprint::{fingerprint_package_dir, hex_encode};
use crate::git::Index;
use crate::ingest::parse_jsonl;
pub use crate::schema::ExtractorSchema;
use crate::store::{FactStore, compute_file_hash, hash_scope_files, scope_files_matching};
use crate::walk::{DiscoveredFile, FilePatterns, validate_target_contained, walk_with_index};
use sha2::{Digest, Sha256};
use siv_ir::fact::FactRecord;
use siv_ir::manifest::{CacheScope, ExtractorManifest, ExtractorRuntimeConfig};
use siv_ir::verdict::TargetReport;
use siv_process::{
    AddressSpaceLimit, EnvPolicy, SubprocessError, SubprocessSpec, VerifierPart, resolve_program,
    run_subprocess, truncate_excerpt,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A scope to extract: `(scope_key, absolute path, cache hash, files the hash covers)`.
type ScopeEntry = (String, PathBuf, String, Vec<PathBuf>);

/// Cap on the extractor's stderr text carried into [`StoreError::ExtractorFailed`].
const EXTRACTOR_STDERR_EXCERPT: usize = 4096;

/// Host cache-semantics generation folded into automatic extractor scope keys (`content_hash`).
///
/// Covers both `per_target` and `per_file` automatic scopes: historical pre-generation hosts could
/// leave a valid `content_hash` with incomplete facts after pruning a nested `per_target` target
/// or with duplicated relations / incomplete facts after duplicate or equivalent `per_file`
/// targets. Generation 3 also retires plans from hosts that could fingerprint one executable
/// and run another by name, or expose a different `argv[0]` to custom tools.
/// Generation 4 changes the payload spelling of the cross-file scope to `per_target`.
///
/// Bump this generation whenever host-side scope selection, target normalization,
/// overlap rejection, or fact attribution semantics change. Because the tag is
/// folded into `cache_entries.content_hash`, upgrade re-extraction is verified before replacing
/// and committed atomically together with the refreshed facts inside `replace_scopes_and_prune`,
/// manual (`extractor_version = 'manual'`) scopes are untouched, and subsequent runs on the same
/// host generation get normal warm cache hits.
pub const HOST_CACHE_SEMANTICS_GENERATION: &str = "host_cache_semantics/v4";

#[derive(Debug, Clone, Default)]
pub struct ExtractorRunStats {
    pub extractor_id: String,
    pub files: usize,
    pub targets: Vec<TargetReport>,
    /// Names and presence only, captured while hashing the cache inputs.
    pub cache_env: BTreeMap<String, bool>,
    /// Always zero. Retained for consumers of the original profile format.
    pub git_fingerprints: usize,
    pub scopes_removed: usize,
    pub cache_hits: usize,
    pub scopes_extracted: usize,
    pub entities_written: usize,
    pub relations_written: usize,
    /// First repeated entity ID in lexical order, collected during fixture replay only.
    pub fixture_duplicate_id: Option<String>,
}

/// Read-only, pre-hashed extraction plan produced by [`prepare_cli_extractor`] without opening
/// or mutating SQLite. Multi-extractor hosts prepare every active extractor first so path, glob,
/// overlap, program-lookup, broken-symlink, and file-read errors all fail closed before opening
/// or modifying `.siv/cache/facts.db`.
#[derive(Debug, Clone)]
pub struct PreparedExtractor {
    program: PreparedProgram,
    extractor_dir: PathBuf,
    manifest: ExtractorManifest,
    runtime_cfg: ExtractorRuntimeConfig,
    project_root: PathBuf,
    scopes: Vec<ScopeEntry>,
    files: usize,
    targets: Vec<TargetReport>,
    hashing: Duration,
    schema: Option<ExtractorSchema>,
    verification_root: PathBuf,
    env_policy: EnvPolicy,
    cache_env: BTreeMap<String, bool>,
}

impl PreparedExtractor {
    pub fn hashing_time(&self) -> Duration {
        self.hashing
    }

    pub fn set_temp_dir(&mut self, temp_dir: &Path) {
        for name in ["TMPDIR", "TMP", "TEMP"] {
            self.env_policy = self.env_policy.clone().set(name, temp_dir);
        }
    }

    /// Bind the cache to validation against these admitted names. Entries created without
    /// this validation are refreshed atomically, and manual ingests are left alone.
    pub fn set_schema(&mut self, schema: ExtractorSchema) {
        let validation = schema.cache_identity();
        for (_, _, hash, _) in &mut self.scopes {
            *hash = combine_hashes(hash, &validation);
        }
        self.schema = Some(schema);
    }

    /// Returns the normalized active `scope_key`s prepared for this extractor.
    pub fn active_scope_keys(&self) -> Vec<&str> {
        self.scopes.iter().map(|(k, _, _, _)| k.as_str()).collect()
    }
}

/// Validates an extractor's manifest command, `file_patterns`, and configured `targets` against
/// `project_root` before opening, pruning, or mutating the Fact Store:
///
/// * `package.version` is not the reserved manual ingestion marker ([`StoreError::ReservedExtractorVersion`]);
/// * `command` is non-empty ([`StoreError::MissingExtractorCommand`]) and `file_patterns` compile
///   ([`StoreError::InvalidFilePattern`]);
/// * every declared target resolves inside `project_root` ([`StoreError::TargetEscapesProject`])
///   and is accessible ([`StoreError::TargetInaccessible`]);
/// * for `cache_scope = "per_target"`, no two configured targets are identical or nested — either
///   lexically after normalization or after canonicalizing in-project symlinks
///   ([`StoreError::OverlappingTargets`]).
pub fn validate_extractor_targets(
    manifest: &ExtractorManifest,
    runtime_cfg: &ExtractorRuntimeConfig,
    project_root: &Path,
) -> Result<()> {
    let extractor_id = &manifest.package.name;
    if manifest.package.version == "manual" {
        return Err(StoreError::ReservedExtractorVersion {
            extractor: extractor_id.clone(),
        });
    }
    if manifest.extractor.command.is_empty() {
        return Err(StoreError::MissingExtractorCommand {
            extractor: extractor_id.clone(),
        });
    }
    // Fail without echoing a value accidentally supplied as NAME=value.
    if let Some(index) = runtime_cfg.pass_env.iter().position(|name| {
        name.is_empty() || name.contains('=') || name.chars().any(char::is_control)
    }) {
        return Err(StoreError::InvalidPassEnv {
            extractor: extractor_id.clone(),
            index,
        });
    }
    let _ = FilePatterns::new(&manifest.extractor.file_patterns)?;

    let project_root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let project_root = project_root.as_path();

    let mut seen_dir_targets: Vec<(String, String, PathBuf)> = Vec::new();
    for cfg in &runtime_cfg.targets {
        let target = cfg.path();
        let abs = project_root.join(target);
        let checked = validate_target_contained(&abs, project_root)
            .map_err(|e| attach_extractor_id(e, extractor_id))?;
        if manifest.extractor.cache_scope == CacheScope::PerTarget {
            let effective = checked.effective_path(project_root);
            let norm = effective_scope_key(project_root, &effective, target);
            let canon = checked.canon_target;
            for (prev_raw, prev_norm, prev_canon) in &seen_dir_targets {
                if scope_keys_overlap(prev_norm, &norm)
                    || canon.starts_with(prev_canon)
                    || prev_canon.starts_with(&canon)
                {
                    return Err(StoreError::OverlappingTargets {
                        extractor: extractor_id.clone(),
                        target_a: prev_raw.clone(),
                        target_b: target.to_owned(),
                    });
                }
            }
            seen_dir_targets.push((target.to_owned(), norm, canon));
        }
    }
    Ok(())
}

/// Runs the full read-only preflight for one CLI extractor without touching SQLite:
/// target validation, extractor/program fingerprinting, directory/file discovery, overlap checks
/// (both direct target-root and indirect symlink-file overlaps), and scope hashing.
pub fn prepare_cli_extractor(
    extractor_dir: &Path,
    manifest: &ExtractorManifest,
    runtime_cfg: &ExtractorRuntimeConfig,
    project_root: &Path,
    no_cache: bool,
) -> Result<PreparedExtractor> {
    ExtractorPreflight::new(project_root, no_cache).prepare(extractor_dir, manifest, runtime_cfg)
}

type ProgramDigests = HashMap<PathBuf, String>;

/// Share one index observation and one digest per physical program in an ordinary run.
/// Discard after preflight, before starting extraction.
pub struct ExtractorPreflight<'a> {
    root: &'a Path,
    program_digests: Option<ProgramDigests>,
    index: Index,
}

impl<'a> ExtractorPreflight<'a> {
    pub fn new(root: &'a Path, no_cache: bool) -> Self {
        let index = if no_cache {
            Index::default()
        } else {
            Index::start(root)
        };
        Self {
            root,
            program_digests: (!no_cache).then(ProgramDigests::new),
            index,
        }
    }

    pub fn prepare(
        &mut self,
        extractor_dir: &Path,
        manifest: &ExtractorManifest,
        runtime_cfg: &ExtractorRuntimeConfig,
    ) -> Result<PreparedExtractor> {
        prepare(
            extractor_dir,
            manifest,
            runtime_cfg,
            self.root,
            self.program_digests.as_mut(),
            (self.root, None),
            &mut self.index,
        )
    }
}

/// Resolve the executable and cwd from the verifier, but discover and report system inputs.
pub fn prepare_cli_extractor_for_verifier(
    extractor_dir: &Path,
    manifest: &ExtractorManifest,
    runtime_cfg: &ExtractorRuntimeConfig,
    project_root: &Path,
    no_cache: bool,
    verification_root: &Path,
    path: Option<&std::ffi::OsStr>,
) -> Result<PreparedExtractor> {
    // Governance always fingerprints the physical inputs of the candidate.
    prepare(
        extractor_dir,
        manifest,
        runtime_cfg,
        project_root,
        (!no_cache).then(ProgramDigests::new).as_mut(),
        (verification_root, path),
        &mut Index::default(),
    )
}

fn prepare(
    extractor_dir: &Path,
    manifest: &ExtractorManifest,
    runtime_cfg: &ExtractorRuntimeConfig,
    project_root: &Path,
    program_digests: Option<&mut ProgramDigests>,
    (verification_root, path): (&Path, Option<&std::ffi::OsStr>),
    index: &mut Index,
) -> Result<PreparedExtractor> {
    let verification_root = verification_root
        .canonicalize()
        .map_err(|source| StoreError::Io {
            path: verification_root.into(),
            source,
        })?;
    validate_extractor_targets(manifest, runtime_cfg, project_root)?;

    let project_root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let project_root_ref = project_root.as_path();

    let extractor_id = &manifest.package.name;
    // Lookup and spawn share the environment policy. Only preflight selects the program.
    let mut env_policy = EnvPolicy::default().pass(runtime_cfg.pass_env.iter().cloned());
    if let Some(p) = path {
        env_policy = env_policy.set("PATH", p);
    }
    let fingerprint_start = Instant::now();
    let (code_hash, program) = compute_extractor_fingerprint(
        extractor_id,
        extractor_dir,
        &manifest.extractor.command,
        &runtime_cfg.options,
        &verification_root,
        &env_policy,
        program_digests,
    )?;

    let code_hash = if manifest.extractor.dependencies.is_empty() {
        code_hash
    } else {
        combine_hashes(
            &code_hash,
            &crate::fingerprint::dependency_fingerprint(
                extractor_dir,
                &manifest.extractor.dependencies,
            )?,
        )
    };

    // Older cache entries cannot tell us whether pass_env used to be set. Include the
    // policy version even for an empty list so removing it also invalidates old entries.
    let (env_hash, cache_env) = environment_fingerprint(&runtime_cfg.pass_env);
    let code_hash = combine_hashes(&code_hash, &env_hash);

    // Fold the host cache-semantics generation and cache_scope kind into the automatic scope hash
    // so historical caches written under older host target/overlap/attribution semantics refresh
    // once atomically (without a destructive CACHE_SCHEMA_VERSION rebuild or touching manual rows).
    let scope_kind = match manifest.extractor.cache_scope {
        CacheScope::PerTarget => "per_target",
        CacheScope::PerFile => "per_file",
    };
    let code_hash = combine_hashes(
        &code_hash,
        &format!("{HOST_CACHE_SEMANTICS_GENERATION}\0{scope_kind}"),
    );

    let mut hashing = fingerprint_start.elapsed();
    let mut files = 0;
    let mut targets = Vec::with_capacity(runtime_cfg.targets.len());
    // Discover target scopes according to declared cache granularity and `file_patterns` (ADR-012)
    let patterns = &manifest.extractor.file_patterns;
    let matcher = FilePatterns::new(patterns)?;
    // (scope_key, abs_path, hash, files): `files` is exactly the file set `hash` was computed over
    let mut scopes: Vec<ScopeEntry> = Vec::new();
    let mut seen_per_file_keys: HashMap<String, (PathBuf, String)> = HashMap::new();
    let mut per_file_canon_owners: HashMap<PathBuf, (String, String)> = HashMap::new();
    let mut dir_file_owners: HashMap<PathBuf, String> = HashMap::new();
    for cfg in &runtime_cfg.targets {
        let target = cfg.path();
        let abs = project_root_ref.join(target);
        // Count the selected files here, before cache lookup or overlapping
        // per-file targets can make a nonempty target look empty.
        let mut record_selection = |matched_files| -> Result<()> {
            if matched_files == 0 && !cfg.is_optional() {
                return Err(StoreError::EmptyTarget {
                    extractor: extractor_id.clone(),
                    target: target.to_owned(),
                    patterns: patterns.clone(),
                    base: match manifest.extractor.cache_scope {
                        CacheScope::PerTarget => "target",
                        CacheScope::PerFile => "project root",
                    },
                });
            }
            targets.push(TargetReport {
                path: target.to_owned(),
                optional: cfg.is_optional(),
                matched_files,
            });
            Ok(())
        };
        match manifest.extractor.cache_scope {
            CacheScope::PerTarget => {
                // One list drives both the cache hash and the payload's `files`.
                // Resolve equivalent paths (`a/../b`, `link/../empty`, macOS case variants) while
                // keeping logical in-project symlink aliases intact.
                let checked = validate_target_contained(&abs, project_root_ref)
                    .map_err(|e| attach_extractor_id(e, extractor_id))?;
                let effective_abs = checked.effective_path(project_root_ref);
                let listed = scope_files_matching(&effective_abs, project_root_ref, &matcher)
                    .map_err(|e| attach_extractor_id(e, extractor_id))?;
                record_selection(listed.len())?;
                // Containment and symlink checks already ran in the walk. Only
                // distinct targets can overlap through an in-project alias.
                if runtime_cfg.targets.len() > 1 {
                    for (file_path, _) in &listed {
                        let resolved = file_path.canonicalize().ok();
                        let canon_file = resolved.unwrap_or_else(|| file_path.clone());
                        if let Some(prev_target) = dir_file_owners.get(&canon_file)
                            && prev_target != target
                        {
                            return Err(StoreError::OverlappingTargets {
                                extractor: extractor_id.clone(),
                                target_a: prev_target.clone(),
                                target_b: target.to_owned(),
                            });
                        }
                        dir_file_owners.insert(canon_file, target.to_owned());
                    }
                }
                let start = Instant::now();
                let raw_hash = hash_scope_files(&listed)?;
                hashing += start.elapsed();
                files += listed.len();
                let norm_key = effective_scope_key(project_root_ref, &effective_abs, target);
                let files = listed.into_iter().map(|(f, _)| f).collect();
                scopes.push((
                    norm_key,
                    effective_abs,
                    combine_hashes(&code_hash, &raw_hash),
                    files,
                ));
            }
            CacheScope::PerFile => {
                // Sorted, `.gitignore`-aware walk that never enters `.git/`, `.siv/`, `target/`
                let candidates = walk_with_index(project_root_ref, &abs, index)
                    .map_err(|e| attach_extractor_id(e, extractor_id))?;
                let mut matched = Vec::new();
                for file in candidates {
                    let f = &file.path;
                    let rel = normalize_rel_path(
                        &f.strip_prefix(project_root_ref)
                            .unwrap_or(f)
                            .to_string_lossy(),
                    );
                    if matcher.is_match(&rel) {
                        matched.push((file, rel));
                    }
                }
                record_selection(matched.len())?;
                let start = Instant::now();
                let digests = fingerprint_files(&matched)?;
                hashing += start.elapsed();
                seen_per_file_keys.reserve(matched.len());
                per_file_canon_owners.reserve(matched.len());
                scopes.reserve(matched.len());
                for ((file, rel), (canon_file, raw_hash)) in matched.into_iter().zip(digests) {
                    let f = file.path;
                    if let Some((prev_canon, prev_hash)) = seen_per_file_keys.get(&rel) {
                        // Identical normalized scope key across equivalent targets (`b`, `a/../b`,
                        // `B`): deduplicate only when canonical file and content hash agree.
                        if *prev_canon == canon_file && *prev_hash == raw_hash {
                            continue;
                        }
                        return Err(StoreError::OverlappingTargets {
                            extractor: extractor_id.clone(),
                            target_a: rel,
                            target_b: target.to_owned(),
                        });
                    }
                    if let Some((prev_rel, prev_target)) = per_file_canon_owners.get(&canon_file)
                        && prev_rel != &rel
                    {
                        // Two distinct logical scope keys pointing to the same physical file
                        // (e.g. `real_dir` + `linked_dir -> real_dir`) would duplicate relations.
                        return Err(StoreError::OverlappingTargets {
                            extractor: extractor_id.clone(),
                            target_a: prev_target.clone(),
                            target_b: target.to_owned(),
                        });
                    }
                    seen_per_file_keys.insert(rel.clone(), (canon_file.clone(), raw_hash.clone()));
                    per_file_canon_owners.insert(canon_file, (rel.clone(), target.to_owned()));
                    files += 1;
                    let inputs = vec![f.clone()];
                    scopes.push((rel, f, combine_hashes(&code_hash, &raw_hash), inputs));
                }
            }
        }
    }

    Ok(PreparedExtractor {
        program,
        extractor_dir: extractor_dir.to_path_buf(),
        manifest: manifest.clone(),
        runtime_cfg: runtime_cfg.clone(),
        project_root,
        verification_root,
        env_policy,
        cache_env,
        scopes,
        hashing,
        files,
        targets,
        schema: None,
    })
}

/// Bound filesystem concurrency on large per-file targets. Keep inventory order
/// (including which read error wins), with no worker startup on small projects.
fn fingerprint_files(files: &[(DiscoveredFile, String)]) -> Result<Vec<(PathBuf, String)>> {
    fn batch(files: &[(DiscoveredFile, String)]) -> Result<Vec<(PathBuf, String)>> {
        let mut checked_parent = None;
        files
            .iter()
            .map(|(file, _)| {
                let path = &file.path;
                let canonical = file.canonical_path(&mut checked_parent);
                let hash = compute_file_hash(path)?;
                Ok((canonical.unwrap_or_else(|| path.clone()), hash))
            })
            .collect()
    }
    const MIN_BATCH: usize = 128;
    if files.len() < MIN_BATCH * 2 {
        return batch(files);
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(4)
        .min(files.len() / MIN_BATCH);
    if workers < 2 {
        return batch(files);
    }
    std::thread::scope(|scope| {
        let jobs = files
            .chunks(files.len().div_ceil(workers))
            .map(|chunk| std::thread::Builder::new().spawn_scoped(scope, move || batch(chunk)))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|source| StoreError::Io {
                path: files[0].0.path.clone(),
                source,
            })?;
        let mut results = Vec::with_capacity(files.len());
        for job in jobs {
            results.extend(
                job.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?,
            );
        }
        Ok(results)
    })
}

/// Executes a [`PreparedExtractor`] against `store`, running the subprocess only for dirty scopes
/// and committing/pruning atomically per extractor.
pub fn execute_prepared_extractor(
    prepared: PreparedExtractor,
    store: &mut FactStore,
    no_cache: bool,
) -> Result<ExtractorRunStats> {
    execute(prepared, store, no_cache, false)
}

/// Certification needs the wire-level identity guarantee before SQLite
/// coalesces equal same-scope rows. Normal extraction keeps its existing policy.
pub fn execute_fixture_extractor(
    prepared: PreparedExtractor,
    store: &mut FactStore,
    no_cache: bool,
) -> Result<ExtractorRunStats> {
    execute(prepared, store, no_cache, true)
}

fn execute(
    prepared: PreparedExtractor,
    store: &mut FactStore,
    no_cache: bool,
    fixture: bool,
) -> Result<ExtractorRunStats> {
    let plan = plan_extraction(prepared, store, no_cache)?;
    let output = capture(&plan.prepared)?;
    commit(plan, output, store, fixture)
}

/// Execute independent extractors in bounded batches after the caller has
/// checked all targets, permissions, scope collisions and package identities.
/// Only subprocess I/O overlaps. A batch retains at most one bounded stdout
/// per job and joins every worker before the caller parses or publishes rows.
/// Results and atomic per-extractor writes follow input order. A shared store
/// error stops further batches and writes, as in the serial path.
pub fn execute_prepared_extractors(
    prepared: Vec<PreparedExtractor>,
    store: &mut FactStore,
    no_cache: bool,
    jobs: std::num::NonZeroUsize,
) -> Vec<Result<(ExtractorRunStats, Duration)>> {
    let mut results = Vec::with_capacity(prepared.len());
    let mut pending = prepared.into_iter();
    while pending.len() > 0 {
        let mut batch = Vec::new();
        for prepared in pending.by_ref().take(jobs.get()) {
            let start = Instant::now();
            let plan = plan_extraction(prepared, store, no_cache);
            let stop = plan.as_ref().is_err_and(StoreError::is_store_wide);
            batch.push((plan, start.elapsed()));
            if stop {
                break;
            }
        }
        let outputs = std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for (plan, _) in &batch {
                // Keep the first job on this thread. A cache hit never
                // occupies a worker. Failed thread creation falls back to
                // serial execution before any process for that job starts.
                let worker = match plan {
                    Ok(plan) if !workers.is_empty() && !plan.prepared.scopes.is_empty() => {
                        std::thread::Builder::new()
                            .spawn_scoped(scope, || timed_capture(&plan.prepared))
                            .ok()
                    }
                    _ => None,
                };
                workers.push(worker);
            }
            workers
                .into_iter()
                .zip(&batch)
                .map(|(worker, (plan, _))| match worker {
                    Some(handle) => Some(
                        handle
                            .join()
                            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                    ),
                    None => plan.as_ref().ok().map(|p| timed_capture(&p.prepared)),
                })
                .collect::<Vec<_>>()
        });
        for ((plan, lookup), output) in batch.into_iter().zip(outputs) {
            let result = plan.and_then(|plan| {
                let (bytes, process) = output.expect("capture for each prepared plan");
                let start = Instant::now();
                let stats = commit(plan, bytes?, store, false)?;
                Ok((stats, lookup + process + start.elapsed()))
            });
            let stop = result.as_ref().is_err_and(StoreError::is_store_wide);
            results.push(result);
            if stop {
                return results;
            }
        }
    }
    results
}

struct ExtractionPlan {
    prepared: PreparedExtractor,
    active_keys: Vec<String>,
    stats: ExtractorRunStats,
}

fn plan_extraction(
    mut prepared: PreparedExtractor,
    store: &FactStore,
    no_cache: bool,
) -> Result<ExtractionPlan> {
    let manifest = &prepared.manifest;
    if manifest.extractor.temporal {
        return Err(StoreError::FactSchema("temporal producer requires paired inputs, single-snapshot extraction cannot validate it".into()));
    }
    let extractor_id = &manifest.package.name;
    let extractor_ver = &manifest.package.version;
    let scopes = &mut prepared.scopes;
    let active_keys: Vec<String> = scopes.iter().map(|(k, _, _, _)| k.clone()).collect();
    let active_key_refs: Vec<&str> = active_keys.iter().map(String::as_str).collect();
    store.check_automatic_manual_collisions(extractor_id, &active_key_refs)?;
    let active_set: HashSet<&str> = active_keys.iter().map(String::as_str).collect();

    // If a persistent cache from an earlier version contains a non-manual scope that overlapped
    // an active `per_target` scope (for example a removed nested target `app/target` under `app`),
    // longest-prefix attribution previously stored nested facts only under the pruned child
    // scope. Force re-extraction of the overlapping active scope so pruning never leaves the outer
    // scope cached with missing facts. Manual (`siv ingest`) scopes are never pruned or touched.
    let mut pruned_overlapping_dirs = Vec::new();
    let cached = store.automatic_scope_hashes(extractor_id, extractor_ver)?;
    let mut scopes_removed = 0;
    for key in cached.keys() {
        if !active_set.contains(key.as_str()) {
            scopes_removed += 1;
            if manifest.extractor.cache_scope == CacheScope::PerTarget {
                pruned_overlapping_dirs.push(key);
            }
        }
    }

    let mut stats = ExtractorRunStats {
        files: prepared.files,
        targets: std::mem::take(&mut prepared.targets),
        cache_env: std::mem::take(&mut prepared.cache_env),
        scopes_removed,
        extractor_id: extractor_id.clone(),
        ..Default::default()
    };
    scopes.retain(|(key, _, hash, _)| {
        let overlaps_pruned = pruned_overlapping_dirs
            .iter()
            .any(|pruned| scope_keys_overlap(key, pruned));
        let hit =
            !no_cache && !overlaps_pruned && cached.get(key).and_then(Option::as_ref) == Some(hash);
        stats.cache_hits += usize::from(hit);
        !hit
    });
    Ok(ExtractionPlan {
        prepared,
        active_keys,
        stats,
    })
}

fn timed_capture(prepared: &PreparedExtractor) -> (Result<Vec<u8>>, Duration) {
    let start = Instant::now();
    let bytes = capture(prepared);
    (bytes, start.elapsed())
}

fn capture(prepared: &PreparedExtractor) -> Result<Vec<u8>> {
    let PreparedExtractor {
        manifest,
        runtime_cfg,
        project_root,
        scopes: dirty,
        ..
    } = prepared;
    if dirty.is_empty() {
        return Ok(Vec::new());
    }
    // Invoke external extractor subprocess with the JSON payload (v1, ADR-012 amendment 5) on
    // stdin and an enforced timeout.
    let input_payload = serde_json::json!({
        "project_root": project_root.to_string_lossy(),
        "cache_scope": manifest.extractor.cache_scope,
        "options": runtime_cfg.options,
        "targets": dirty.iter().map(|(k, p, _, files)| serde_json::json!({
            "scope_key": k,
            "path": p.to_string_lossy(),
            "files": files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    });

    launch(prepared, &input_payload)
}

/// Both wire protocols use the same executable, environment, timeout and output checks.
fn launch(prepared: &PreparedExtractor, input_payload: &serde_json::Value) -> Result<Vec<u8>> {
    let PreparedExtractor {
        program,
        extractor_dir,
        manifest,
        runtime_cfg,
        verification_root,
        env_policy,
        ..
    } = prepared;
    let extractor_id = &manifest.package.name;
    let args = manifest.extractor.command[1..].iter().map(|arg| {
        VerifierPart::ExtractorArg(extractor_dir)
            .resolve(verification_root, arg)
            .value
    });
    let timeout_ms = runtime_cfg.timeout_ms.max(1);
    let spec = SubprocessSpec::new(program.path.as_os_str(), args)
        .cwd(verification_root)
        .stdin(serde_json::to_vec(input_payload).unwrap_or_default())
        .timeout(Duration::from_millis(timeout_ms))
        .env(env_policy.clone())
        .address_space_limit(AddressSpaceLimit::from_mb(runtime_cfg.memory_limit_mb));
    let max_stdout = spec.max_stdout_bytes;

    program.revalidate()?;
    let output = run_subprocess(&spec).map_err(|e| launch_error(extractor_id, e))?;

    if output.timed_out {
        return Err(StoreError::ExtractorTimeout {
            extractor: extractor_id.clone(),
            timeout_ms,
        });
    }
    if output.output_limit_exceeded {
        return Err(StoreError::ExtractorOutputLimit {
            extractor: extractor_id.clone(),
            limit_bytes: max_stdout,
        });
    }
    if !output.success() {
        // Non-zero exit, death by signal, or output pipes held open by an escaped descendant
        // (the capture may be incomplete): never silently accept partial facts.
        let mut detail = truncate_excerpt(&output.stderr, EXTRACTOR_STDERR_EXCERPT);
        if let siv_process::ExitOutcome::Signal(_) = output.exit {
            let summary = output.failure_summary();
            detail = if detail.is_empty() {
                summary
            } else {
                format!("{summary}: {detail}")
            };
        } else if output.pipes_abandoned || output.failure_summary().contains("address-space limit")
        {
            detail = format!("{detail} ({})", output.failure_summary());
        }
        return Err(StoreError::ExtractorFailed {
            extractor: extractor_id.clone(),
            exit_code: match output.exit {
                siv_process::ExitOutcome::Code(c) => Some(c),
                _ => None,
            },
            stderr: detail,
        });
    }
    Ok(output.stdout)
}

fn commit(
    plan: ExtractionPlan,
    stdout_bytes: Vec<u8>,
    store: &mut FactStore,
    fixture: bool,
) -> Result<ExtractorRunStats> {
    let ExtractionPlan {
        prepared,
        active_keys,
        mut stats,
    } = plan;
    let PreparedExtractor {
        manifest,
        project_root,
        scopes: dirty,
        schema,
        ..
    } = prepared;
    let extractor_id = &manifest.package.name;
    let extractor_ver = &manifest.package.version;
    if dirty.is_empty() {
        if stats.scopes_removed != 0 {
            store.prune_missing_scopes(extractor_id, extractor_ver, &active_keys)?;
        }
        return Ok(stats);
    }
    let (records, _) = parse_jsonl(Cursor::new(stdout_bytes))?;

    if fixture {
        let mut seen = HashSet::new();
        stats.fixture_duplicate_id = records
            .iter()
            .filter_map(|r| match r {
                FactRecord::Entity { id, .. } if !seen.insert(id) => Some(id),
                _ => None,
            })
            .min()
            .cloned();
    }
    // Partition emitted records back into their owning dirty scopes using normalized path boundaries
    let mut by_scope: BTreeMap<String, Vec<FactRecord>> = BTreeMap::new();
    for (k, _, _, _) in &dirty {
        by_scope.insert(k.clone(), Vec::new());
    }
    let project_root_str = project_root.to_string_lossy().replace('\\', "/");
    if let Some(schema) = &schema {
        schema.check_batch(extractor_id, &records)?;
    }
    for rec in records {
        let sf_raw = match &rec {
            FactRecord::Header { .. } => continue,
            FactRecord::Entity { source_file, .. } => source_file.as_str(),
            FactRecord::Relation { source_file, .. } => source_file.as_str(),
        };
        let target_key = attribute_source_file(
            extractor_id,
            manifest.extractor.cache_scope,
            sf_raw,
            &project_root_str,
            &by_scope,
        )?;
        by_scope.entry(target_key).or_default().push(rec);
    }

    let owned_batches: Vec<(String, String, Vec<FactRecord>)> = dirty
        .into_iter()
        .map(|(key, _, hash, _)| {
            let recs = by_scope.remove(&key).unwrap_or_default();
            (key, hash, recs)
        })
        .collect();
    let batch_refs: Vec<(&str, &str, &[FactRecord])> = owned_batches
        .iter()
        .map(|(k, h, r)| (k.as_str(), h.as_str(), r.as_slice()))
        .collect();
    let (e, r) =
        store.replace_scopes_and_prune(extractor_id, extractor_ver, &batch_refs, &active_keys)?;
    stats.scopes_extracted = owned_batches.len();
    stats.entities_written = e;
    stats.relations_written = r;

    Ok(stats)
}

/// Runs a CLI subprocess extractor (ADR-004 / ADR-012):
/// prepares scopes and hashes ([`prepare_cli_extractor`]), then executes dirty scopes and commits
/// atomically into SQLite ([`execute_prepared_extractor`]).
pub fn run_cli_extractor(
    extractor_dir: &Path,
    manifest: &ExtractorManifest,
    runtime_cfg: &ExtractorRuntimeConfig,
    project_root: &Path,
    store: &mut FactStore,
    no_cache: bool,
) -> Result<ExtractorRunStats> {
    let prepared =
        prepare_cli_extractor(extractor_dir, manifest, runtime_cfg, project_root, no_cache)?;
    execute_prepared_extractor(prepared, store, no_cache)
}

fn attach_extractor_id(err: StoreError, extractor_id: &str) -> StoreError {
    match err {
        StoreError::TargetEscapesProject {
            extractor: None,
            target,
            resolved,
            project_root,
        } => StoreError::TargetEscapesProject {
            extractor: Some(extractor_id.to_string()),
            target,
            resolved,
            project_root,
        },
        StoreError::TargetInaccessible {
            extractor: None,
            target,
            reason,
        } => StoreError::TargetInaccessible {
            extractor: Some(extractor_id.to_string()),
            target,
            reason,
        },
        other => other,
    }
}

/// The error for a subprocess that could not be launched; the PATH lookup behind the fingerprint
/// and the spawn itself report a missing program identically.
fn launch_error(extractor_id: &str, e: SubprocessError) -> StoreError {
    match e {
        SubprocessError::Spawn { program, source } => StoreError::Io {
            path: PathBuf::from(program),
            source,
        },
        other => StoreError::ExtractorLaunch {
            extractor: extractor_id.to_string(),
            detail: other.to_string(),
        },
    }
}

fn attribute_source_file(
    extractor_id: &str,
    cache_scope: CacheScope,
    sf_raw: &str,
    project_root_str: &str,
    dirty: &BTreeMap<String, Vec<FactRecord>>,
) -> Result<String> {
    let norm_sf = normalize_source_file(sf_raw, project_root_str);

    // Synthetic/empty source_file is only allowed when there is a single unambiguous dirty scope
    if norm_sf.is_empty() {
        if dirty.len() == 1 {
            return Ok(dirty.first_key_value().unwrap().0.clone());
        }
        return Err(StoreError::UnattributableFact {
            extractor: extractor_id.to_string(),
            source_file: sf_raw.to_string(),
        });
    }

    if has_parent_traversal(&norm_sf) {
        return Err(StoreError::UnattributableFact {
            extractor: extractor_id.to_string(),
            source_file: sf_raw.to_string(),
        });
    }

    match cache_scope {
        CacheScope::PerFile => {
            if dirty.contains_key(&norm_sf) {
                return Ok(norm_sf);
            }
            // Allow component-boundary suffix match only for relative paths and when unique
            // (e.g. target-relative path). Unstripped absolute paths outside `project_root` fail closed.
            if !is_abs_normalized(&norm_sf) {
                let matches: Vec<&str> = dirty
                    .keys()
                    .filter(|k| {
                        path_ends_with_components(k, &norm_sf)
                            || path_ends_with_components(&norm_sf, k)
                    })
                    .map(String::as_str)
                    .collect();
                if matches.len() == 1 {
                    return Ok(matches[0].to_string());
                }
            }
            Err(StoreError::UnattributableFact {
                extractor: extractor_id.to_string(),
                source_file: sf_raw.to_string(),
            })
        }
        CacheScope::PerTarget => {
            // Prefer the most specific (longest) directory prefix matching on `/` component boundary
            let mut best: Option<&str> = None;
            for k in dirty.keys() {
                let matched = (k == "." && !is_abs_normalized(&norm_sf))
                    || norm_sf == *k
                    || norm_sf.starts_with(&format!("{k}/"))
                    || (dirty.len() == 1
                        && !sf_raw.starts_with('/')
                        && !is_abs_normalized(&norm_sf)
                        && !norm_sf.contains('/'));
                if matched && best.map(|b| k.len() > b.len()).unwrap_or(true) {
                    best = Some(k.as_str());
                }
            }
            best.map(String::from)
                .ok_or_else(|| StoreError::UnattributableFact {
                    extractor: extractor_id.to_string(),
                    source_file: sf_raw.to_string(),
                })
        }
    }
}

fn effective_scope_key(project_root: &Path, effective_abs: &Path, raw_target: &str) -> String {
    if let Ok(rel) = effective_abs.strip_prefix(project_root) {
        let s = rel.to_string_lossy();
        if s.is_empty() {
            return ".".to_string();
        }
        return normalize_rel_path(&s);
    }
    normalize_rel_path(raw_target)
}

fn scope_keys_overlap(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b
        || a == "."
        || b == "."
        || b.starts_with(&format!("{a}/"))
        || a.starts_with(&format!("{b}/"))
}

fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => {}
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        if replaced.trim() == "." || replaced.trim() == "./" {
            ".".to_string()
        } else {
            String::new()
        }
    } else {
        parts.join("/")
    }
}

fn normalize_source_file(raw: &str, project_root_str: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let root = project_root_str.trim_end_matches('/');
    if root.is_empty() {
        return if let Some(after_sep) = replaced.strip_prefix('/') {
            normalize_rel_path(after_sep)
        } else {
            normalize_rel_path(&replaced)
        };
    }
    if replaced == root {
        return String::new();
    }
    if let Some(after_sep) = replaced
        .strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        return normalize_rel_path(after_sep);
    }
    let norm = normalize_rel_path(&replaced);
    if replaced.starts_with('/') && !norm.is_empty() {
        format!("/{norm}")
    } else if replaced.starts_with('/') {
        "/".to_string()
    } else {
        norm
    }
}

fn is_abs_normalized(path: &str) -> bool {
    path.starts_with('/')
        || path
            .as_bytes()
            .get(..3)
            .is_some_and(|b| b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/')
}

fn path_ends_with_components(full: &str, suffix: &str) -> bool {
    if suffix.is_empty() {
        return false;
    }
    if full == suffix {
        return true;
    }
    let full_parts: Vec<&str> = full.split('/').collect();
    let suf_parts: Vec<&str> = suffix.split('/').collect();
    suf_parts.len() <= full_parts.len()
        && full_parts[full_parts.len() - suf_parts.len()..] == suf_parts[..]
}

fn has_parent_traversal(path: &str) -> bool {
    path.split('/').any(|seg| seg == "..")
}

/// Computes a deterministic SHA-256 fingerprint of everything an extraction depends on besides
/// the scope's own files:
///
/// * the extractor package directory (excluding test fixtures, virtualenvs, and build caches)
///   plus any local script referenced in `command`, so editing any extractor source or helper
///   file invalidates cached facts automatically (ADR-012);
/// * the executable `command[0]` resolves to, found exactly as the spawn will find it (see
///   [`PreparedProgram`]), so upgrading `siv-extract-sql`, its bundled parser, or the
///   `python3` that runs a script invalidates cached facts too;
/// * a non-empty `options` table, through its canonical serialization (sorted keys), so changing
///   any option re-extracts every scope while key order in `runtime.toml` is irrelevant; empty
///   options leave their part of the fingerprint unchanged.
///
/// A `command` that cannot be resolved fails here with the error the spawn would report.
fn compute_extractor_fingerprint(
    extractor_id: &str,
    extractor_dir: &Path,
    command: &[String],
    options: &serde_json::Map<String, serde_json::Value>,
    project_root: &Path,
    env: &EnvPolicy,
    program_digests: Option<&mut ProgramDigests>,
) -> Result<(String, PreparedProgram)> {
    // Use the launcher's package-first lookup. Package files are read once
    // by the normal walk, including explicit inputs under excluded paths.
    // A relative script can also be supplied by the verifier's working
    // directory. Record its bytes without hashing the temporary checkout path.
    let mut referenced = Vec::new();
    let mut args = Sha256::new();
    args.update(b"command-files/v1\0");
    for (position, arg) in command.iter().enumerate().skip(1) {
        let part = VerifierPart::ExtractorArg(extractor_dir).resolve(project_root, arg);
        let Some(file) = part.input.filter(|p| p.is_file()) else {
            continue;
        };
        args.update((position as u64).to_le_bytes());
        args.update(arg.as_bytes());
        args.update(b"\0");
        if file.starts_with(extractor_dir) {
            args.update(b"package\0");
            referenced.push(file);
        } else {
            args.update(b"external-file\0");
            args.update(hash_file_streaming(&file)?);
        }
    }
    let mut code = fingerprint_package_dir(extractor_dir, &referenced)?;
    if command.len() > 1 {
        // Version even the empty file set. A now-missing script must not
        // recover a hit written when working-directory scripts were ignored.
        code = combine_hashes(&code, &hex_encode(&args.finalize()));
    }
    let name = &command[0];
    let program = prepare_program(extractor_id, name, project_root, env, program_digests)?;
    let identity = match &program.digest {
        Some(hash) => format!("program\0{name}\0{hash}"),
        None => "program\0<uncached>".to_string(),
    };
    let code = combine_hashes(&code, &identity);
    if options.is_empty() {
        return Ok((code, program));
    }
    let mut canonical = String::new();
    write_canonical_json(&serde_json::Value::Object(options.clone()), &mut canonical);
    let code = combine_hashes(&code, &format!("options\0{canonical}"));
    Ok((code, program))
}

/// Identity of the program an extractor runs: `command[0]` as written plus the SHA-256 of the
/// bytes of the file it resolves to.
///
/// Keep the absolute invocation path too. Executing the canonical target directly
/// can break virtual environments and multi-call binaries.
///
/// The content is hashed rather than `(path, size, mtime)`: package managers and `cp -p`
/// preserve mtimes, a same-size rebuild (`sqlparser` patch release, a recompiled extractor) keeps
/// the size, and an upgrade that changes the path (`/usr/bin/python3.12` -> `python3.13`) must
/// invalidate while a move that keeps the bytes must not. The path is deliberately not part of
/// the identity, so the same extractor installed elsewhere (another CI runner, a cache restored
/// to another prefix) keeps its cache. `command[0]` as written is, because a multi-call binary
/// (busybox `sh`) behaves differently per name. Hashing 10-30 MB costs on the order of 10 ms
/// (see ADR-012 amendment 8 for measurements).
///
/// Not covered, by design: shared libraries and data the executable loads (`libpython`, the
/// Python standard library, a `#!` interpreter named inside a script). Bump the package version
/// or an option when only those change.
#[derive(Debug, Clone)]
struct PreparedProgram {
    path: PathBuf,
    target: PathBuf,
    digest: Option<String>,
}

impl PreparedProgram {
    // A path check cannot exclude replacement between this check and exec.
    fn revalidate(&self) -> Result<()> {
        let changed = || StoreError::Io {
            path: self.path.clone(),
            source: std::io::Error::other("extractor program changed since preflight"),
        };
        if physical_target(&self.path)? != self.target {
            return Err(changed());
        }
        if let Some(expected) = &self.digest
            && hash_file_streaming(&self.target)? != *expected
        {
            return Err(changed());
        }
        Ok(())
    }
}

fn physical_target(path: &Path) -> Result<PathBuf> {
    path.canonicalize().map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Physical directory of the host, shared by all extractor plans and doctor.
/// Resolve an external launcher symlink once, even if a package manager later moves it.
pub fn extractor_bin_dir() -> Option<&'static Path> {
    use std::sync::OnceLock;
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(|| std::env::current_exe().ok()?.canonicalize().ok())
        .as_deref()?
        .parent()
}

fn companion_name(program: &str) -> Option<&'static str> {
    ["siv-extract-sql", "siv-extract-k8s", "siv-extract-scip"]
        .into_iter()
        .find(|name| {
            program == *name
                || (cfg!(windows)
                    && (program.eq_ignore_ascii_case(name)
                        || program.eq_ignore_ascii_case(&format!("{name}.exe"))))
        })
}

/// Only the three bare companion commands are installation-relative. The resolved
/// sibling must be a real executable, even in a source build with no bundle markers.
pub fn resolve_stdlib_program(program: &str) -> Result<PathBuf> {
    let invalid = |path: &Path, reason: &'static str| StoreError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::other(reason),
    };
    let name = companion_name(program)
        .ok_or_else(|| invalid(Path::new(program), "unknown stdlib extractor"))?;
    let dir = extractor_bin_dir()
        .ok_or_else(|| invalid(Path::new(program), "cannot locate the SIV executable"))?;
    let path = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let metadata = path.symlink_metadata().map_err(|source| StoreError::Io {
        path: path.clone(),
        source,
    })?;
    if !metadata.is_file() || physical_target(&path)? != path {
        return Err(invalid(
            &path,
            "expected a regular SIV companion, not a link",
        ));
    }
    let spec = SubprocessSpec::new(path.as_os_str(), Vec::<&str>::new());
    let found = resolve_program(&spec).map_err(|e| launch_error(name, e))?;
    if found != path {
        return Err(invalid(&path, "unexpected SIV companion path"));
    }
    Ok(path)
}

// Drive-relative and root-relative Windows paths depend on implicit drive state.
#[cfg(windows)]
fn validate_windows_command(path: &Path) -> Result<()> {
    use std::path::Component;
    if !path.is_absolute()
        && (path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))))
    {
        return Err(StoreError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::other("use a fully qualified or project-relative program"),
        });
    }
    Ok(())
}

/// Resolve exactly the invocation that extractor preflight would select, including
/// installation-relative companions. Governance fingerprints this file separately.
pub fn resolve_extractor_program(
    extractor_id: &str,
    name: &str,
    project_root: &Path,
    env: &EnvPolicy,
) -> Result<PathBuf> {
    Ok(prepare_program(extractor_id, name, project_root, env, None)?.path)
}

fn prepare_program(
    extractor_id: &str,
    name: &str,
    project_root: &Path,
    env: &EnvPolicy,
    program_digests: Option<&mut ProgramDigests>,
) -> Result<PreparedProgram> {
    let (path, target) = if companion_name(name).is_some() {
        let path = resolve_stdlib_program(name)?;
        (path.clone(), path)
    } else {
        // Explicit paths and custom commands retain the child's cwd and PATH policy.
        #[cfg(windows)]
        validate_windows_command(Path::new(name))?;
        let program = VerifierPart::ExtractorProgram.resolve(project_root, name);
        let spec = SubprocessSpec::new(program.value, Vec::<&str>::new())
            .cwd(project_root)
            .env(env.clone());
        let path = resolve_program(&spec).map_err(|e| launch_error(extractor_id, e))?;
        if !path.is_absolute() {
            return Err(StoreError::Io {
                path,
                source: std::io::Error::other("expected an absolute extractor path"),
            });
        }
        let target = physical_target(&path)?;
        (path, target)
    };
    // Only share the byte digest. Resolution, invocation path and command name are
    // per extractor, and revalidate() always reads the executable again at launch.
    let digest = if let Some(digests) = program_digests {
        Some(if let Some(digest) = digests.get(&target) {
            digest.clone()
        } else {
            let digest = hash_file_streaming(&target)?;
            digests.insert(target.clone(), digest.clone());
            digest
        })
    } else {
        None
    };
    Ok(PreparedProgram {
        path,
        target,
        digest,
    })
}

/// SHA-256 of a file's bytes without holding the file in memory (executables are large).
pub fn hash_file_streaming(path: &Path) -> Result<String> {
    use std::io::Read;
    let io = |source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut file = std::fs::File::open(path).map_err(io)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

/// Deterministic JSON text: object keys sorted, no insignificant whitespace.
fn write_canonical_json(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::Value::String(k.clone()).to_string());
                out.push(':');
                write_canonical_json(&map[k], out);
            }
            out.push('}');
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

fn combine_hashes(a: &str, b: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(a.as_bytes());
    hasher.update(b"\0");
    hasher.update(b.as_bytes());
    hex_encode(&hasher.finalize())
}

/// Bind the cache to the explicit `pass_env` names and unconditionally forwarded environment
/// inputs (locale and time zone, `siv_process::BASE_ENV_PREFIXES`, plus names listed in
/// `SIV_SUBPROCESS_ENV_PASSTHROUGH`), without storing their values.
/// Names are a set. Native bytes distinguish non-Unicode values and an empty value
/// remains distinct from a variable missing from the parent environment.
fn environment_fingerprint(names: &[String]) -> (String, BTreeMap<String, bool>) {
    let mut presence = BTreeMap::new();
    let mut hash = Sha256::new();
    hash.update(b"pass_env/v3");
    for name in names.iter().collect::<BTreeSet<_>>() {
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        let value = std::env::var_os(name);
        presence.insert(name.clone(), value.is_some());
        if let Some(value) = value {
            let bytes = value.as_encoded_bytes();
            hash.update([1]);
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        } else {
            hash.update([0]);
        }
    }
    let passthrough_raw = std::env::var(siv_process::ENV_PASSTHROUGH).ok();
    let extra_names: Vec<&str> = passthrough_raw
        .as_deref()
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut forwarded: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    for (k, v) in std::env::vars_os() {
        let Some(name) = k.to_str() else { continue };
        let matches_extra = extra_names
            .iter()
            .chain(siv_process::LOCALE_ENV_NAMES)
            .any(|cand| {
                if cfg!(windows) {
                    name.eq_ignore_ascii_case(cand)
                } else {
                    name == *cand
                }
            });
        let matches_prefix = siv_process::BASE_ENV_PREFIXES.iter().any(|pre| {
            if cfg!(windows) {
                name.get(..pre.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(pre))
            } else {
                name.starts_with(pre)
            }
        });
        if matches_prefix || matches_extra {
            presence.insert(name.to_owned(), true);
            forwarded.insert(k.as_encoded_bytes().to_vec(), v.as_encoded_bytes().to_vec());
        }
    }
    hash.update(b"\0forwarded\0");
    hash.update((forwarded.len() as u64).to_le_bytes());
    for (k, v) in forwarded {
        hash.update((k.len() as u64).to_le_bytes());
        hash.update(&k);
        hash.update((v.len() as u64).to_le_bytes());
        hash.update(&v);
    }
    (hex_encode(&hash.finalize()), presence)
}

// A made-up stale hash would miss even if the host generation were accidentally removed.
// Reconstruct the 1c4789e key with the same package, executable, environment and file bytes.
#[test]
fn prepared_scopes_invalidate_real_pre_generation_keys() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .unwrap();
    let ext = root.join("tests");
    let rt = ExtractorRuntimeConfig {
        targets: vec!["src".into()],
        ..Default::default()
    };
    let mut manifest: ExtractorManifest = serde_json::from_value(serde_json::json!({
        "package": {"name": "legacy", "version": "0.1.0"},
        "extractor": {"dependencies": [], "cache_scope": "per_target", "command": ["python3"],
                      "file_patterns": ["**/lib.rs"]}
    }))
    .unwrap();
    let (code, _) = compute_extractor_fingerprint(
        &manifest.package.name,
        &ext,
        &manifest.extractor.command,
        &rt.options,
        &root,
        &EnvPolicy::default(),
        Some(&mut ProgramDigests::new()),
    )
    .unwrap();
    let legacy = combine_hashes(&code, &environment_fingerprint(&rt.pass_env).0);
    let file = root.join("src/lib.rs");
    for (kind, key, raw) in [
        (
            CacheScope::PerTarget,
            "src",
            hash_scope_files(&[(file.clone(), "lib.rs".into())]).unwrap(),
        ),
        (
            CacheScope::PerFile,
            "src/lib.rs",
            compute_file_hash(&file).unwrap(),
        ),
    ] {
        manifest.extractor.cache_scope = kind;
        let prepared = prepare_cli_extractor(&ext, &manifest, &rt, &root, false).unwrap();
        assert_eq!(prepared.active_scope_keys(), [key]);
        assert_eq!(prepared.scopes[0].3.as_slice(), std::slice::from_ref(&file));
        assert_ne!(prepared.scopes[0].2, combine_hashes(&legacy, &raw), "{key}");
        let scope = match manifest.extractor.cache_scope {
            CacheScope::PerTarget => "directory", // Historical payload spelling.
            CacheScope::PerFile => "per_file",
        };
        for generation in [2, 3] {
            let old = combine_hashes(
                &legacy,
                &format!("host_cache_semantics/v{generation}\0{scope}"),
            );
            assert_ne!(prepared.scopes[0].2, combine_hashes(&old, &raw), "{key}");
        }
    }
}

#[test]
fn companion_commands_are_exact_names_and_never_paths() {
    for name in ["siv-extract-sql", "siv-extract-k8s", "siv-extract-scip"] {
        assert_eq!(companion_name(name), Some(name));
        assert_eq!(companion_name(&format!("./{name}")), None);
        assert_eq!(companion_name(&format!("/opt/SIV bin/{name}")), None);
        assert_eq!(companion_name(&format!(r"C:\SIV bin\{name}.exe")), None);
        assert_eq!(companion_name(&format!(r"\\server\bin\{name}.exe")), None);
        assert_eq!(companion_name(&format!("{name}.cmd")), None);
        assert_eq!(
            companion_name(&format!("{name}.EXE")),
            cfg!(windows).then_some(name)
        );
    }
    assert_eq!(companion_name("siv-extract-custom"), None);
    #[cfg(windows)]
    {
        assert!(validate_windows_command(Path::new(r"C:tool.exe")).is_err());
        assert!(validate_windows_command(Path::new(r"\bin\tool.exe")).is_err());
        assert!(validate_windows_command(Path::new(r"C:\SIV bin\tool.exe")).is_ok());
        assert!(validate_windows_command(Path::new(r"\\server\bin\tool.exe")).is_ok());
        assert!(validate_windows_command(Path::new(r".\bin\tool.exe")).is_ok());
    }
}

#[cfg(all(test, unix))]
#[test]
fn preflight_shares_only_program_bytes_and_rechecks_each_launch() {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = std::env::temp_dir().join(format!("siv_preflight_program_{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let dir = root.join("package");
    fs::create_dir(&dir).unwrap();
    fs::write(root.join("input.txt"), "input").unwrap();
    let binary = root.join("interpreter");
    let alias = root.join("alias");
    let original = "#!/bin/sh\nexit 0\n";
    fs::write(&binary, original).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&binary, &alias).unwrap();
    let rt = ExtractorRuntimeConfig {
        targets: vec![".".into()],
        ..Default::default()
    };
    let manifest = |path: &Path| -> ExtractorManifest {
        serde_json::from_value(serde_json::json!({
            "package": {"name": "shared", "version": "0.1.0"},
            "extractor": {"dependencies": [], "cache_scope": "per_target", "command": [path],
                          "file_patterns": ["input.txt"]}
        }))
        .unwrap()
    };
    let mut session = ExtractorPreflight::new(&root, false);
    let first = session.prepare(&dir, &manifest(&binary), &rt).unwrap();
    let second = session.prepare(&dir, &manifest(&alias), &rt).unwrap();
    assert_eq!(session.program_digests.as_ref().unwrap().len(), 1);
    assert_eq!(first.program.digest, second.program.digest);
    assert_eq!(first.program.path, binary);
    assert_eq!(second.program.path, alias);
    assert_ne!(
        first.scopes[0].2, second.scopes[0].2,
        "command spelling matters"
    );
    first.program.revalidate().unwrap();
    second.program.revalidate().unwrap();

    // Even a same-size replacement must be detected at launch and in a new preflight.
    fs::write(&binary, "#!/bin/sh\nexit 1\n").unwrap();
    assert!(first.program.revalidate().is_err());
    assert!(second.program.revalidate().is_err());
    let refreshed = prepare_cli_extractor(&dir, &manifest(&alias), &rt, &root, false).unwrap();
    assert_ne!(refreshed.program.digest, second.program.digest);

    // Retargeting an alias to another copy of the same bytes is a separate change.
    let copy = root.join("another");
    fs::copy(&binary, &copy).unwrap();
    fs::remove_file(&alias).unwrap();
    symlink(&copy, &alias).unwrap();
    assert!(refreshed.program.revalidate().is_err());
    let mut uncached = ExtractorPreflight::new(&root, true);
    let plan = uncached.prepare(&dir, &manifest(&alias), &rt).unwrap();
    assert!(plan.program.digest.is_none());
    assert!(uncached.program_digests.is_none());
    fs::remove_dir_all(root).unwrap();
}
