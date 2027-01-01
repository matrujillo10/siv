//! Paired processing validates both snapshots before committing a scope.
use super::*;
use crate::{TemporalSnapshot, store::validate_record_ids};
use serde::{Deserialize, Deserializer};
use siv_ir::manifest::ExtractorTarget;
use std::ffi::OsStr;

#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EntityPair {
    pub previous_id: String,
    pub modified: bool,
}

#[derive(Debug, Default)]
pub struct TemporalScope {
    pub scope_key: String,
    /// Covers both file sets, program, options, environment and declared schema.
    pub fingerprint: String,
    pub current: Vec<FactRecord>,
    pub previous: Vec<FactRecord>,
    /// Explicit current ID → previous ID and semantic change. Equal IDs alone
    /// never identify a pair.
    pub pairs: BTreeMap<String, EntityPair>,
}

pub struct PreparedTemporal<'a> {
    plan: PreparedExtractor,
    inputs: BTreeMap<String, (Input<'a>, Input<'a>)>,
    pub stats: ExtractorRunStats,
    pub previous_targets: Vec<TargetReport>,
}

enum PairSource<'a> {
    Snapshot(&'a TemporalSnapshot),
    Fixture {
        cwd: &'a Path,
        path: Option<&'a OsStr>,
    },
}

impl TemporalSnapshot {
    /// Low-level process host for an already trusted producer. Callers must use the
    /// candidate's verifier configuration, including its producer schema.
    pub fn extract(
        &self,
        extractor_dir: &Path,
        manifest: &ExtractorManifest,
        runtime: &ExtractorRuntimeConfig,
        schema: &ExtractorSchema,
    ) -> Result<Vec<TemporalScope>> {
        self.prepare_extractor(extractor_dir, manifest, runtime, schema)?
            .execute()
    }

    pub fn prepare_extractor(
        &self,
        extractor_dir: &Path,
        manifest: &ExtractorManifest,
        runtime: &ExtractorRuntimeConfig,
        schema: &ExtractorSchema,
    ) -> Result<PreparedTemporal<'_>> {
        PreparedTemporal::prepare_pair(
            self.candidate(),
            self.previous(),
            extractor_dir,
            manifest,
            runtime,
            schema,
            PairSource::Snapshot(self),
        )
    }
}

impl TemporalScope {
    /// Run a trusted package against two explicit fixture roots without Git.
    /// The host performs the same preflight, schema and pair checks as a paired run.
    /// Layout and preflight errors are fatal. The inner result preserves producer
    /// defects as evidence against this fixture alongside its selected file count.
    /// For protected replay only the verifier supplies the working directory
    /// and PATH. The original fixture still supplies both sets of inputs.
    pub fn run_fixture(
        input: &Path,
        extractor_dir: &Path,
        manifest: &ExtractorManifest,
        options: &serde_json::Map<String, serde_json::Value>,
        schema: &ExtractorSchema,
        verifier: Option<(&Path, Option<&OsStr>)>,
    ) -> Result<(usize, Result<Self>)> {
        let root = |name| {
            let path = input.join(name);
            let meta = path.symlink_metadata().map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
            if !meta.is_dir() {
                return Err(invalid(format!(
                    "expected a fixture directory at {}",
                    path.display()
                )));
            }
            path.canonicalize()
                .map_err(|source| StoreError::Io { path, source })
        };
        let current = root("current")?;
        let previous = root("previous")?;
        let runtime = ExtractorRuntimeConfig {
            targets: vec![ExtractorTarget::optional(".")],
            trusted: true,
            options: options.clone(),
            ..Default::default()
        };
        let (cwd, path) = verifier.unwrap_or((&current, None));
        let plan = PreparedTemporal::prepare_pair(
            &current,
            &previous,
            extractor_dir,
            manifest,
            &runtime,
            schema,
            PairSource::Fixture { cwd, path },
        )?;
        let selected = plan.stats.files;
        // A single optional target produces no batch if both sides are empty.
        Ok((
            selected,
            plan.execute()
                .map(|mut scopes| scopes.pop().unwrap_or_default()),
        ))
    }

    /// Parse the oracle with the same row and pair grammar as producer output.
    pub fn expected_fixture(bytes: &[u8]) -> Result<Self> {
        let scope = decode(bytes, ".".into(), String::new())?;
        validate_pairs(&scope)?;
        Ok(scope)
    }
}

impl<'a> PreparedTemporal<'a> {
    /// Use the consumer's full target selection with two disposable source
    /// trees and the project's trusted verifier. There is no Git checkout.
    pub fn prepare_integration(
        roots: (&'a Path, &'a Path),
        extractor_dir: &Path,
        manifest: &ExtractorManifest,
        runtime: &ExtractorRuntimeConfig,
        schema: &ExtractorSchema,
        verifier: &Path,
        temp_dir: &Path,
    ) -> Result<Self> {
        let (current, previous) = roots;
        let mut prepared = Self::prepare_pair(
            current,
            previous,
            extractor_dir,
            manifest,
            runtime,
            schema,
            PairSource::Fixture {
                cwd: verifier,
                path: None,
            },
        )?;
        prepared.plan.set_temp_dir(temp_dir);
        Ok(prepared)
    }

    fn prepare_pair(
        current_root: &'a Path,
        previous_root: &'a Path,
        extractor_dir: &Path,
        manifest: &ExtractorManifest,
        runtime: &ExtractorRuntimeConfig,
        schema: &ExtractorSchema,
        source: PairSource<'_>,
    ) -> Result<Self> {
        if !manifest.extractor.temporal {
            return Err(invalid(
                "set [extractor] temporal = true for paired extraction",
            ));
        }
        if manifest.extractor.cache_scope != CacheScope::PerTarget {
            return Err(invalid("temporal extractors require per_target"));
        }
        if runtime.targets.is_empty() {
            return Err(invalid("temporal extraction requires a target"));
        }
        let verifier = match source {
            PairSource::Snapshot(_) => (current_root, None),
            PairSource::Fixture { cwd, path } => (cwd, path),
        };
        let mut digests = ProgramDigests::new();
        let mut side = |root: &Path| -> Result<_> {
            // Check emptiness on the union of each target's two file lists.
            let mut cfg = runtime.clone();
            cfg.targets.clear();
            for target in &runtime.targets {
                if present(root, target.path())? {
                    cfg.targets.push(ExtractorTarget::optional(target.path()));
                }
            }
            let mut plan = prepare(
                extractor_dir,
                manifest,
                &cfg,
                root,
                Some(&mut digests),
                verifier,
                &mut Index::default(),
            )?;
            plan.set_schema(schema.clone());
            let scopes = cfg
                .targets
                .iter()
                .zip(std::mem::take(&mut plan.scopes))
                .map(|(target, scope)| (target.path().to_owned(), scope))
                .collect::<BTreeMap<_, _>>();
            Ok((plan, scopes))
        };
        let (mut plan, mut current) = side(current_root)?;
        let (prior, mut previous) = side(previous_root)?;
        plan.hashing += prior.hashing;
        let mut stats = ExtractorRunStats {
            extractor_id: manifest.package.name.clone(),
            cache_env: plan.cache_env.clone(),
            ..Default::default()
        };
        let mut previous_targets = Vec::new();
        let mut inputs = BTreeMap::new();
        let producer = &manifest.package.name;
        for target in &runtime.targets {
            let new_scope = current.remove(target.path());
            let old_scope = previous.remove(target.path());
            let key = new_scope
                .as_ref()
                .or(old_scope.as_ref())
                .map(|scope| scope.0.clone())
                .ok_or_else(|| StoreError::TargetInaccessible {
                    extractor: Some(producer.clone()),
                    target: target.path().into(),
                    reason: "path is absent from both snapshots".into(),
                })?;
            if let Some(other) = inputs
                .keys()
                .find(|k: &&String| scope_keys_overlap(k, &key))
            {
                return Err(StoreError::OverlappingTargets {
                    extractor: producer.clone(),
                    target_a: other.clone(),
                    target_b: key,
                });
            }
            let new = Input::from_scope(current_root, &key, new_scope)?;
            let old = Input::from_scope(previous_root, &key, old_scope)?;
            if let PairSource::Snapshot(git) = source {
                git.validate_inputs(&new.files, &old.files)
                    .map_err(invalid)?;
            }
            let report = |matched_files| TargetReport {
                path: target.path().to_owned(),
                optional: target.is_optional(),
                matched_files,
            };
            stats.targets.push(report(new.files.len()));
            previous_targets.push(report(old.files.len()));
            stats.files += new.files.len() + old.files.len();
            if new.files.is_empty() && old.files.is_empty() {
                if target.is_optional() {
                    continue;
                }
                return Err(StoreError::EmptyTarget {
                    extractor: producer.clone(),
                    target: key,
                    patterns: manifest.extractor.file_patterns.clone(),
                    base: "previous and current target",
                });
            }
            inputs.insert(key, (new, old));
        }

        stats.scopes_extracted = inputs.len();
        Ok(PreparedTemporal {
            plan,
            inputs,
            stats,
            previous_targets,
        })
    }
}

impl PreparedTemporal<'_> {
    pub fn active_scope_keys(&self) -> Vec<&str> {
        self.inputs.keys().map(String::as_str).collect()
    }
    pub fn hashing_time(&self) -> Duration {
        self.plan.hashing
    }
    pub fn execute(self) -> Result<Vec<TemporalScope>> {
        self.process(None).map(|(batches, _)| batches)
    }

    /// Apply the project cache policy. Uncached callers supply a disposable
    /// candidate store, so no temporal payload is needed in that mode.
    pub fn execute_project(
        self,
        current: &mut FactStore,
        no_cache: bool,
    ) -> Result<(Vec<TemporalScope>, ExtractorRunStats)> {
        if no_cache {
            let pkg = self.plan.manifest.package.clone();
            let (batches, mut stats) = self.process(None)?;
            let rows = batches
                .iter()
                .map(|s| {
                    (
                        s.scope_key.as_str(),
                        s.fingerprint.as_str(),
                        s.current.as_slice(),
                    )
                })
                .collect::<Vec<_>>();
            (stats.entities_written, stats.relations_written) =
                current.replace_scopes_batch(&pkg.name, &pkg.version, &rows)?;
            return Ok((batches, stats));
        }
        self.process(Some(current))
    }

    fn process(
        self,
        store: Option<&mut FactStore>,
    ) -> Result<(Vec<TemporalScope>, ExtractorRunStats)> {
        let Self {
            plan,
            inputs,
            mut stats,
            ..
        } = self;
        let schema = plan
            .schema
            .as_ref()
            .expect("temporal preflight sets schema");
        let producer = &plan.manifest.package.name;
        let version = &plan.manifest.package.version;
        let cached = store
            .as_ref()
            .map(|s| s.automatic_scope_hashes(producer, version))
            .transpose()?
            .unwrap_or_default();
        stats.scopes_removed = cached.keys().filter(|k| !inputs.contains_key(*k)).count();
        let mut hits = HashSet::new();
        let mut results = Vec::new();
        for (key, (new, old)) in inputs {
            let fingerprint = combine_hashes(
                &combine_hashes("temporal/v2", &key),
                &combine_hashes(&old.digest, &new.digest),
            );
            let mut scope = if let Some(reader) = &store
                && cached.get(&key).and_then(Option::as_ref) == Some(&fingerprint)
            {
                hits.insert(key.clone());
                reader.read_temporal(producer, version, key, fingerprint)?
            } else {
                let payload = serde_json::json!({
                    "project_root": new.root,
                    "previous_project_root": old.root,
                    "cache_scope": "per_target",
                    "options": plan.runtime_cfg.options,
                    "targets": [{
                        "scope_key": key, "path": new.path, "files": new.files,
                        "previous": { "path": old.path, "files": old.files }
                    }]
                });
                let stdout = launch(&plan, &payload)?;
                decode(&stdout, key, fingerprint)?
            };
            validate_side(&mut scope.current, &new, producer, schema)?;
            validate_side(&mut scope.previous, &old, producer, schema)?;
            validate_pairs(&scope)?;
            results.push(scope);
        }
        validate_shared_entities(&results)?;
        stats.cache_hits = hits.len();
        stats.scopes_extracted = results.len() - hits.len();
        if let Some(writer) = store
            && (stats.scopes_extracted != 0 || stats.scopes_removed != 0)
        {
            let active = results
                .iter()
                .map(|s| s.scope_key.clone())
                .collect::<Vec<_>>();
            let dirty = results
                .iter()
                .filter(|s| !hits.contains(&s.scope_key))
                .collect::<Vec<_>>();
            (stats.entities_written, stats.relations_written) =
                writer.replace_temporal(producer, version, &dirty, &active)?;
        }
        Ok((results, stats))
    }
}

fn invalid(message: impl std::fmt::Display) -> StoreError {
    StoreError::FactSchema(format!("temporal extractor: {message}"))
}

/// A missing component is a legitimate addition or deletion. A broken symlink,
/// inaccessible directory or path escape must still fail preflight.
fn present(root: &Path, target: &str) -> Result<bool> {
    if target.is_empty()
        || !Path::new(target).is_relative()
        || Path::new(target)
            .components()
            .any(|p| p.as_os_str() == ".git")
    {
        return Err(invalid(format!(
            "expected a project-relative target, got {target:?}"
        )));
    }
    // A whole subproject may be new. An inaccessible root is still an error.
    if !root.try_exists().map_err(|source| StoreError::Io {
        path: root.to_owned(),
        source,
    })? {
        return Ok(false);
    }
    Ok(crate::walk::resolve_target(&root.join(target), root)?.is_some())
}

/// At projection time each ID has just one interpretation per snapshot. A
/// shared node may appear in independent scopes only with identical evidence,
/// including a matching pair (or the absence of one) on each occurrence.
fn validate_shared_entities(scopes: &[TemporalScope]) -> Result<()> {
    if scopes.len() < 2 {
        return Ok(());
    }
    let mut current = HashMap::new();
    let mut previous = HashMap::new();
    for scope in scopes {
        let reverse = scope
            .pairs
            .iter()
            .map(|(id, p)| (&p.previous_id, (id, p.modified)))
            .collect::<HashMap<_, _>>();
        for row in &scope.current {
            if let FactRecord::Entity { id, .. } = row {
                let value = (row, scope.pairs.get(id));
                if current.insert(id, value).is_some_and(|v| v != value) {
                    return Err(invalid(format!(
                        "conflicting current entity or pair for {id:?} across targets"
                    )));
                }
            }
        }
        for row in &scope.previous {
            if let FactRecord::Entity { id, .. } = row {
                let value = (row, reverse.get(id).copied());
                if previous.insert(id, value).is_some_and(|v| v != value) {
                    return Err(invalid(format!(
                        "conflicting previous entity or pair for {id:?} across targets"
                    )));
                }
            }
        }
    }
    Ok(())
}

struct Input<'a> {
    root: &'a Path,
    path: PathBuf,
    files: Vec<PathBuf>,
    digest: String,
}
impl<'a> Input<'a> {
    fn from_scope(root: &'a Path, key: &str, scope: Option<ScopeEntry>) -> Result<Self> {
        let (path, files, digest) = match scope {
            Some((key, path, hash, files)) => (path, files, combine_hashes(&key, &hash)),
            None => (root.join(key), Vec::new(), "absent".into()),
        };
        if root.to_str().is_none()
            || path.to_str().is_none()
            || files.iter().any(|file| file.to_str().is_none())
        {
            return Err(invalid(
                "the JSON extractor protocol requires UTF-8 input paths",
            ));
        }
        if files.iter().any(|file| file.starts_with(root.join(".git"))) {
            return Err(invalid(
                "narrow temporal file_patterns to exclude .git metadata",
            ));
        }
        Ok(Self {
            root,
            path,
            files,
            digest,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Current,
    Previous,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    snapshot: Side,
    #[serde(default, deserialize_with = "pair_if_present")]
    pair: Option<EntityPair>,
    #[serde(deserialize_with = "FactRecord::deserialize_body")]
    fact: FactRecord,
}

fn pair_if_present<'de, D: Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<EntityPair>, D::Error> {
    EntityPair::deserialize(input).map(Some)
}

fn decode(bytes: &[u8], scope_key: String, fingerprint: String) -> Result<TemporalScope> {
    let mut scope = TemporalScope {
        scope_key,
        fingerprint,
        ..Default::default()
    };
    for (i, line) in bytes.split(|b| *b == b'\n').enumerate() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let json_error = |e: serde_json::Error| StoreError::InvalidJsonl {
            line: i + 1,
            message: e.to_string(),
        };
        let row: Row = serde_json::from_slice(line).map_err(json_error)?;
        let fact = row.fact;
        if let Some(pair) = row.pair {
            let (Side::Current, FactRecord::Entity { id, .. }) = (&row.snapshot, &fact) else {
                return Err(invalid("only a current entity may carry a pair"));
            };
            scope.pairs.insert(id.clone(), pair);
        }
        match row.snapshot {
            Side::Current => scope.current.push(fact),
            Side::Previous => scope.previous.push(fact),
        }
    }
    Ok(scope)
}

fn validate_side(
    facts: &mut [FactRecord],
    input: &Input<'_>,
    producer: &str,
    schema: &ExtractorSchema,
) -> Result<()> {
    let mut seen = HashSet::new();
    validate_record_ids(producer, facts)?;
    schema.check_batch(producer, facts)?;
    if input.files.is_empty() && !facts.is_empty() {
        return Err(invalid("cannot emit facts for an empty snapshot target"));
    }
    let files = input.files.iter().collect::<HashSet<_>>();
    for record in facts {
        let source = match record {
            FactRecord::Entity {
                id, source_file, ..
            } => {
                if !seen.insert(id.clone()) {
                    return Err(invalid(format!(
                        "duplicate entity ID {id:?} within one snapshot target"
                    )));
                }
                source_file
            }
            FactRecord::Relation { source_file, .. } => source_file,
            FactRecord::Header { .. } => {
                return Err(invalid("unexpected header in temporal cache"));
            }
        };
        if !source.is_empty() {
            let relative =
                normalize_source_file(source, &input.root.to_string_lossy().replace('\\', "/"));
            if is_abs_normalized(&relative)
                || has_parent_traversal(&relative)
                || !files.contains(&input.root.join(&relative))
            {
                return Err(invalid(format!(
                    "source {source:?} is outside its snapshot target"
                )));
            }
            *source = relative;
        }
    }
    Ok(())
}

fn validate_pairs(scope: &TemporalScope) -> Result<()> {
    let previous = scope
        .previous
        .iter()
        .filter_map(|e| match e {
            FactRecord::Entity { id, fact_type, .. } => Some((id, fact_type)),
            _ => None,
        })
        .collect::<HashMap<_, _>>();
    let mut used = HashSet::new();
    for record in &scope.current {
        if let FactRecord::Entity { id, fact_type, .. } = record
            && let Some(pair) = scope.pairs.get(id)
        {
            let prior = &pair.previous_id;
            if previous.get(prior).copied() != Some(fact_type) || !used.insert(prior) {
                return Err(invalid(format!(
                    "current entity {id:?} needs a unique previous {fact_type} entity, got {prior:?}"
                )));
            }
        }
    }
    if used.len() != scope.pairs.len() {
        return Err(invalid(
            "pair in temporal cache refers to a missing current entity",
        ));
    }
    Ok(())
}

#[test]
fn repeated_entity_id_is_not_silently_overwritten() {
    let row = br#"{"snapshot":"current","fact":{"kind":"entity","type":"raw.Function","id":"a","id":"b"}}"#;
    assert!(
        decode(row, String::new(), String::new())
            .unwrap_err()
            .to_string()
            .contains("duplicate fact field")
    );
}
