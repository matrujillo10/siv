use crate::binder::flatten_binder_in;
use crate::error::{PkgError, Result};
use siv_ir::GovernanceDecl;
use siv_ir::ast::{BinderDecl, Declaration, ExceptionsDecl, RulesetDecl, ScenarioExpect, SivFile};
use siv_ir::ir::ResolvedBinder;
use siv_ir::manifest::{
    BackendExecution, BackendManifest, DepSpec, DepsManifest, ExtractorManifest, PackageKind,
    PresetManifest, RulesetManifest, RuntimeManifest,
};
use siv_lang::{TypeEnv, parse_file, typecheck_files};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct LoadedBackend {
    pub dir: PathBuf,
    pub manifest: BackendManifest,
}

#[derive(Debug, Clone)]
pub struct LoadedRuleset {
    pub root: PathBuf,
    pub origin: PackageOrigin,
    pub manifest: RulesetManifest,
    pub files: Vec<SivFile>,
    pub backends: Vec<LoadedBackend>,
    /// Optional bundled stack extractors discovered under `extractors/*/siv.extractor.toml` (ADR-012).
    pub bundled_extractors: BTreeMap<String, LoadedExtractor>,
}

#[derive(Debug, Clone)]
pub struct LoadedPreset {
    pub root: PathBuf,
    pub manifest: PresetManifest,
    pub file: SivFile,
    pub binder: BinderDecl,
}

/// Where a package comes from, for the extractor `trusted` boundary (ADR-012 amendment 3).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PackageOrigin {
    /// The package and its manifest resolve inside the project and outside its Git cache,
    /// with no external origin inherited from a dependency or enclosing ruleset.
    #[default]
    InRepo,
    /// Running code from this package requires `trusted = true` in `siv/runtime.toml`.
    External {
        /// Human-readable provenance used in error messages.
        description: String,
    },
}

impl PackageOrigin {
    pub fn is_external(&self) -> bool {
        matches!(self, PackageOrigin::External { .. })
    }
}

#[derive(Debug, Clone)]
pub struct LoadedExtractor {
    pub root: PathBuf,
    pub origin: PackageOrigin,
    pub manifest: ExtractorManifest,
    /// Parsed `schema.siv` declaring emitted Fact IR entities, attributes, and relations (ADR-012).
    pub schema: std::sync::Arc<TypeEnv>,
}

#[derive(Debug, Clone)]
pub struct LoadedProject {
    pub root: PathBuf,
    pub deps: DepsManifest,
    pub runtime: RuntimeManifest,
    pub rulesets: BTreeMap<String, LoadedRuleset>,
    pub presets: BTreeMap<String, LoadedPreset>,
    pub extractors: BTreeMap<String, LoadedExtractor>,
    /// Each manual producer has a separate schema, independent of the rulesets.
    pub ingest_schemas: BTreeMap<String, std::sync::Arc<TypeEnv>>,
    pub ruleset: Option<RulesetDecl>,
    pub exceptions: Option<ExceptionsDecl>,
    pub governance: Option<GovernanceDecl>,
    pub resolved_binder: ResolvedBinder,
    pub binding_sources: crate::BindingSources,
    pub type_env: TypeEnv,
}

/// Detects the single kind-encoded manifest (`siv.<kind>.toml`) in `dir` (ADR-009).
pub fn detect_package_kind(dir: &Path) -> Result<(PackageKind, PathBuf)> {
    let template_manifest = dir.join("siv.template.toml");
    if template_manifest.is_file() {
        return Err(unsupported_in_v1(
            &template_manifest,
            "`siv.template.toml` (System Templates)",
            "publish rulesets, presets and extractors as separate packages",
        ));
    }
    let mut found = Vec::new();
    for kind in PackageKind::ALL {
        let p = dir.join(kind.manifest_filename());
        if p.is_file() {
            found.push((kind, p));
        }
    }
    match found.len() {
        0 => Err(PkgError::NoManifest(dir.to_path_buf())),
        1 => {
            let policy = dir.join("governance.siv");
            if policy.is_file() {
                read_siv(&policy)?;
            }
            Ok(found.into_iter().next().unwrap())
        }
        _ => Err(PkgError::MultipleManifests {
            dir: dir.to_path_buf(),
            found: found
                .into_iter()
                .map(|(k, _)| k.manifest_filename().to_string())
                .collect(),
        }),
    }
}

pub fn load_project(project_root: &Path) -> Result<LoadedProject> {
    load_project_with_cache(project_root, project_root, None)
}

/// Governance supplies an independent scratch root per revision. Never reuse the
/// ordinary project's mutable Git dependency checkouts in a comparison.
pub fn load_project_with_cache(
    project_root: &Path,
    cache_root: &Path,
    snapshot: Option<&Path>,
) -> Result<LoadedProject> {
    let siv_dir = project_root.join("siv");
    let deps_path = siv_dir.join("deps.toml");
    if !deps_path.is_file() {
        return Err(PkgError::MissingProjectFile(deps_path));
    }
    let deps: DepsManifest = read_toml_checked(&deps_path, reject_unsupported_dep_keys)?;
    if let Some(repo) = snapshot {
        crate::snapshot::check_dependencies(&deps, &siv_dir, repo)?;
    }
    let governance = load_project_governance(&siv_dir.join("governance.siv"))?;
    reject_governance_in_other_project_files(&siv_dir)?;

    let runtime = read_runtime(project_root)?;

    // Load ruleset packages
    let mut rulesets = BTreeMap::new();
    for (dep_name, spec) in &deps.rulesets {
        let pkg_dir = resolve_dep_path(cache_root, &siv_dir, dep_name, spec, snapshot.is_some())?;
        let mut loaded = load_ruleset_package(&pkg_dir)?;
        loaded.origin =
            package_origin(project_root, dep_name, spec, &pkg_dir, PackageKind::Ruleset)?;
        rulesets.insert(dep_name.clone(), loaded);
    }

    // Load preset packages
    let mut presets = BTreeMap::new();
    for (dep_name, spec) in &deps.presets {
        let pkg_dir = resolve_dep_path(cache_root, &siv_dir, dep_name, spec, snapshot.is_some())?;
        let loaded = load_preset_package(&pkg_dir)?;
        presets.insert(dep_name.clone(), loaded);
    }

    // Load standalone extractor packages declared in `siv/deps.toml`
    let mut extractors = BTreeMap::new();
    for (dep_name, spec) in &deps.extractors {
        let pkg_dir = resolve_dep_path(cache_root, &siv_dir, dep_name, spec, snapshot.is_some())?;
        let mut loaded = load_extractor_package(&pkg_dir)?;
        loaded.origin = package_origin(
            project_root,
            dep_name,
            spec,
            &pkg_dir,
            PackageKind::Extractor,
        )?;
        extractors.insert(dep_name.clone(), loaded);
    }

    // Register bundled extractors from imported rulesets as `<ruleset>/<extractor>` (opt-in via runtime.toml, ADR-012)
    for (rs_name, rs) in &mut rulesets {
        for (ext_key, ext) in &mut rs.bundled_extractors {
            let scoped_key = format!("{rs_name}/{ext_key}");
            // An external ruleset can choose which code it bundles, even when a
            // particular extractor resolves inside the consumer's project.
            ext.origin = match &rs.origin {
                PackageOrigin::External { description } => PackageOrigin::External {
                    description: format!("bundled in ruleset '{rs_name}', a {description}"),
                },
                PackageOrigin::InRepo => path_origin(
                    project_root,
                    &ext.root,
                    PackageKind::Extractor,
                    &format!("bundled extractor '{scoped_key}'"),
                )?,
            };
            extractors.entry(scoped_key).or_insert_with(|| ext.clone());
        }
    }

    // Discover project-local extractors under `siv/extractors/*/siv.extractor.toml` (ADR-012)
    let local_extractors_dir = siv_dir.join("extractors");
    if local_extractors_dir.is_dir() {
        let mut subdirs: Vec<PathBuf> = fs::read_dir(&local_extractors_dir)
            .map_err(|source| PkgError::Io {
                path: local_extractors_dir.clone(),
                source,
            })?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for sub in subdirs {
            if sub
                .join(PackageKind::Extractor.manifest_filename())
                .is_file()
            {
                let mut loaded = load_extractor_package(&sub)?;
                let key = sub
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&loaded.manifest.package.name)
                    .to_string();
                if extractors.contains_key(&key) {
                    return Err(PkgError::DuplicateExtractorKey {
                        key,
                        local_path: sub,
                    });
                }
                loaded.origin = path_origin(
                    project_root,
                    &sub,
                    PackageKind::Extractor,
                    &format!("discovered extractor '{key}'"),
                )?;
                extractors.insert(key, loaded);
            }
        }
    }

    validate_extractor_identities(&deps, &runtime, &extractors)?;

    // Load project .siv files
    let mut all_siv_files: Vec<SivFile> = Vec::new();
    for rs in rulesets.values() {
        all_siv_files.extend(rs.files.clone());
    }
    for pr in presets.values() {
        all_siv_files.push(pr.file.clone());
    }

    let ruleset_path = siv_dir.join("ruleset.siv");
    let mut project_ruleset = None;
    if ruleset_path.is_file() {
        let f = read_siv(&ruleset_path)?;
        let ruleset_decls: Vec<&RulesetDecl> = f
            .declarations
            .iter()
            .filter_map(|d| match d {
                Declaration::Ruleset(r) => Some(r),
                _ => None,
            })
            .collect();
        if ruleset_decls.len() > 1 {
            return Err(PkgError::MultipleProjectDeclarations {
                path: ruleset_path,
                kind: "ruleset",
                names: ruleset_decls.iter().map(|r| r.name.clone()).collect(),
            });
        }
        project_ruleset = ruleset_decls.into_iter().next().cloned();
        all_siv_files.push(f);
    }

    let binder_path = siv_dir.join("binder.siv");
    if !binder_path.is_file() {
        return Err(PkgError::MissingProjectFile(binder_path));
    }
    let root_binder_file = read_siv(&binder_path)?;
    let root_binders: Vec<&BinderDecl> = root_binder_file
        .declarations
        .iter()
        .filter_map(|d| match d {
            Declaration::Binder(b) => Some(b),
            _ => None,
        })
        .collect();
    if root_binders.len() > 1 {
        return Err(PkgError::MultipleProjectDeclarations {
            path: binder_path,
            kind: "binder",
            names: root_binders.iter().map(|b| b.name.clone()).collect(),
        });
    }
    let root_binder = root_binders
        .into_iter()
        .next()
        .cloned()
        .ok_or_else(|| PkgError::MissingProjectFile(binder_path.clone()))?;

    // Flatten modular binder (imports + presets + strict conflict detection + overrides)
    let (resolved_binder, extra_binder_files) =
        flatten_binder_in(project_root, &binder_path, &root_binder, &presets, snapshot)?;
    all_siv_files.push(root_binder_file);
    all_siv_files.extend(extra_binder_files);

    let exceptions_path = siv_dir.join("exceptions.siv");
    let mut project_exceptions = None;
    if exceptions_path.is_file() {
        let f = read_siv(&exceptions_path)?;
        let exc_decls: Vec<&ExceptionsDecl> = f
            .declarations
            .iter()
            .filter_map(|d| match d {
                Declaration::Exceptions(e) => Some(e),
                _ => None,
            })
            .collect();
        if exc_decls.len() > 1 {
            return Err(PkgError::MultipleProjectDeclarations {
                path: exceptions_path,
                kind: "exceptions",
                names: exc_decls.iter().map(|e| e.name.clone()).collect(),
            });
        }
        project_exceptions = exc_decls.into_iter().next().cloned();
        all_siv_files.push(f);
    }

    let type_env = typecheck_files(&all_siv_files)?;

    // Validate `override ... exclude where` filters against each target binding's source and metamodel types
    let all_mms: Vec<String> = Vec::new();
    for binding in &resolved_binder.bindings {
        if binding.exclusions.is_empty() {
            continue;
        }
        let src_qi = siv_ir::ast::QualIdent::new(
            binding.source_type.split('.').map(String::from).collect(),
            binding.defined_in.clone(),
        );
        let src_canon = type_env.resolve_entity_or_subset(&all_mms, &src_qi).ok();
        let target_canons: Vec<String> = binding
            .targets
            .iter()
            .filter_map(|t| {
                let qi = siv_ir::ast::QualIdent::new(
                    t.split('.').map(String::from).collect(),
                    binding.defined_in.clone(),
                );
                type_env.resolve_entity_or_subset(&all_mms, &qi).ok()
            })
            .collect();
        for excl in &binding.exclusions {
            siv_lang::typecheck_binder_filter(
                &type_env,
                &excl.exclude_where,
                src_canon.as_deref(),
                &target_canons,
            )?;
        }
    }

    let ingest_schemas = collect_ingest_schemas(project_root, &runtime)?;
    let binding_sources = crate::BindingSources::resolve(
        &resolved_binder,
        &type_env,
        &runtime,
        &extractors,
        &ingest_schemas,
    )?;
    let project = LoadedProject {
        binding_sources,
        ingest_schemas,
        root: project_root.to_path_buf(),
        deps,
        runtime,
        rulesets,
        presets,
        extractors,
        ruleset: project_ruleset,
        exceptions: project_exceptions,
        governance,
        resolved_binder,
        type_env,
    };
    if let Some(repo) = snapshot {
        crate::snapshot::check_files(&project, repo, cache_root)?;
    }
    Ok(project)
}

pub fn load_ruleset_package(dir: &Path) -> Result<LoadedRuleset> {
    let (kind, manifest_path) = detect_package_kind(dir)?;
    if kind != PackageKind::Ruleset {
        return Err(PkgError::UnexpectedPackageKind {
            dir: dir.to_path_buf(),
            expected: PackageKind::Ruleset.manifest_filename().to_string(),
            found: kind.manifest_filename().to_string(),
        });
    }
    let manifest: RulesetManifest = read_toml(&manifest_path)?;
    let mut files = Vec::new();

    let mm_path = contain_within_dir(dir, &manifest.ruleset.metamodel)?;
    if mm_path.is_file() {
        files.push(read_siv(&mm_path)?);
    }

    if !manifest.ruleset.rules.is_empty() {
        for rel in &manifest.ruleset.rules {
            let p = contain_within_dir(dir, rel)?;
            files.push(read_siv(&p)?);
        }
    } else {
        let rules_dir = dir.join("rules");
        if rules_dir.is_dir() {
            let mut entries: Vec<PathBuf> = fs::read_dir(&rules_dir)
                .map_err(|source| PkgError::Io {
                    path: rules_dir.clone(),
                    source,
                })?
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("siv"))
                .collect();
            entries.sort();
            for p in entries {
                files.push(read_siv(&p)?);
            }
        }
    }

    // Discover optional Back-ends under `backends/*/backend.toml` (ADR-009)
    let mut backends = Vec::new();
    let backends_dir = dir.join("backends");
    if backends_dir.is_dir() {
        let mut subdirs: Vec<PathBuf> = fs::read_dir(&backends_dir)
            .map_err(|source| PkgError::Io {
                path: backends_dir.clone(),
                source,
            })?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for sub in subdirs {
            let btoml = sub.join("backend.toml");
            if btoml.is_file() {
                let bman: BackendManifest =
                    read_toml_checked(&btoml, reject_unsupported_backend_keys)?;
                // Resolve within this package. A misspelled rule must not attach to
                // an unrelated declaration after project composition.
                if !matches!(bman.execution, BackendExecution::Declarative) {
                    let mut declarations = files.iter().flat_map(|file| &file.declarations);
                    let opaque = declarations.clone().any(|decl| {
                        matches!(decl, Declaration::OpaqueRule(rule) if rule.name.as_dotted() == bman.rule)
                    });
                    if !opaque {
                        let reason = if declarations.any(|decl| {
                            matches!(decl, Declaration::Rule(rule) if rule.name.as_dotted() == bman.rule)
                        }) {
                            "is declarative and already runs in SIV. Remove this backend manifest"
                        } else {
                            "does not exist in this package"
                        };
                        return Err(PkgError::BackendTarget {
                            path: btoml,
                            backend: bman.id,
                            rule: bman.rule,
                            reason,
                        });
                    }
                }
                backends.push(LoadedBackend {
                    dir: sub,
                    manifest: bman,
                });
            }
        }
    }

    // Discover optional bundled extractors under `extractors/*/siv.extractor.toml` (ADR-012)
    let mut bundled_extractors = BTreeMap::new();
    let extractors_dir = dir.join("extractors");
    if extractors_dir.is_dir() {
        let mut subdirs: Vec<PathBuf> = fs::read_dir(&extractors_dir)
            .map_err(|source| PkgError::Io {
                path: extractors_dir.clone(),
                source,
            })?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for sub in subdirs {
            if sub
                .join(PackageKind::Extractor.manifest_filename())
                .is_file()
            {
                let loaded = load_extractor_package(&sub)?;
                let key = sub
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&loaded.manifest.package.name)
                    .to_string();
                bundled_extractors.insert(key, loaded);
            }
        }
    }

    Ok(LoadedRuleset {
        root: dir.to_path_buf(),
        origin: PackageOrigin::InRepo,
        manifest,
        files,
        backends,
        bundled_extractors,
    })
}

fn read_fact_schema(path: &Path, references: &[String]) -> Result<std::sync::Arc<TypeEnv>> {
    if !path.is_file() {
        return Err(PkgError::FactSchema {
            path: path.to_owned(),
            detail: "missing schema. Declare the producer's output in a metamodel".into(),
        });
    }
    let file = read_siv(path)?;
    if file.declarations.is_empty()
        || !file
            .declarations
            .iter()
            .all(|d| matches!(d, Declaration::Metamodel(_)))
    {
        return Err(PkgError::FactSchema {
            path: path.to_owned(),
            detail: "expected one or more metamodel declarations only".into(),
        });
    }
    let mut schema = typecheck_files(&[file])?;
    // Resolve the entire vocabulary first. The producer's output field map is
    // the allow-list shared by run, certification, binding and attribution.
    // Preserve declarations and ancestry for relation signatures.
    for name in references {
        if schema.entity_fields.remove(name).is_none() {
            return Err(PkgError::FactSchema {
                path: path.to_owned(),
                detail: format!(
                    "unknown or repeated reference_types entry '{name}', use a declared canonical entity name"
                ),
            });
        }
    }
    Ok(std::sync::Arc::new(schema))
}

fn read_runtime(root: &Path) -> Result<RuntimeManifest> {
    let path = root.join("siv/runtime.toml");
    if path.is_file() {
        read_toml_checked(&path, reject_unsupported_runtime_keys)
    } else {
        Ok(RuntimeManifest::default())
    }
}

pub fn missing_ingest_schema(id: &str) -> String {
    let mut msg =
        format!("manual producer '{id}' requires a schema. Configure [ingest] in siv/runtime.toml");
    if !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        msg.push_str(&format!(" or add siv/ingest/{id}.siv"));
    }
    msg
}

/// Manual inputs are declared independently of the presence of an ingest database.
/// Discover files rather than interpreting user-supplied producer IDs as paths.
pub fn load_ingest_schemas(root: &Path) -> Result<BTreeMap<String, std::sync::Arc<TypeEnv>>> {
    collect_ingest_schemas(root, &read_runtime(root)?)
}

fn collect_ingest_schemas(
    root: &Path,
    runtime: &RuntimeManifest,
) -> Result<BTreeMap<String, std::sync::Arc<TypeEnv>>> {
    let dir = root.join("siv/ingest");
    let io = |source| PkgError::Io {
        path: dir.clone(),
        source,
    };
    let mut schemas = BTreeMap::new();
    for (id, config) in &runtime.ingest {
        let file = contain_within_dir(root, &config.schema)?;
        schemas.insert(
            id.clone(),
            read_fact_schema(&file, &config.reference_types)?,
        );
    }
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(schemas),
        Err(e) => return Err(io(e)),
    };
    let mut paths = entries
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(io)?;
    paths.sort();
    for path in paths {
        if path.extension().is_none_or(|ext| ext != "siv") {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| PkgError::FactSchema {
                path: path.clone(),
                detail: "producer ID must be UTF-8".into(),
            })?;
        if schemas.contains_key(id) {
            return Err(PkgError::FactSchema {
                path: path.clone(),
                detail: format!("manual producer '{id}' already declared in siv/runtime.toml"),
            });
        }
        let file = contain_within_dir(root, &format!("siv/ingest/{id}.siv"))?;
        schemas.insert(id.to_owned(), read_fact_schema(&file, &[])?);
    }
    Ok(schemas)
}

pub fn load_extractor_package(dir: &Path) -> Result<LoadedExtractor> {
    let (kind, manifest_path) = detect_package_kind(dir)?;
    if kind != PackageKind::Extractor {
        return Err(PkgError::UnexpectedPackageKind {
            dir: dir.to_path_buf(),
            expected: PackageKind::Extractor.manifest_filename().to_string(),
            found: kind.manifest_filename().to_string(),
        });
    }
    let manifest: ExtractorManifest =
        read_toml_checked(&manifest_path, reject_unsupported_extractor_keys)?;
    let rel = manifest.extractor.schema.as_deref().unwrap_or("schema.siv");
    let schema = read_fact_schema(
        &contain_within_dir(dir, rel)?,
        &manifest.extractor.reference_types,
    )?;
    Ok(LoadedExtractor {
        root: dir.to_path_buf(),
        origin: PackageOrigin::InRepo,
        manifest,
        schema,
    })
}

fn load_preset_package(dir: &Path) -> Result<LoadedPreset> {
    let (kind, manifest_path) = detect_package_kind(dir)?;
    if kind != PackageKind::Preset {
        return Err(PkgError::UnexpectedPackageKind {
            dir: dir.to_path_buf(),
            expected: PackageKind::Preset.manifest_filename().to_string(),
            found: kind.manifest_filename().to_string(),
        });
    }
    let manifest: PresetManifest = read_toml(&manifest_path)?;
    let preset_path = contain_within_dir(dir, &manifest.preset.entry)?;
    let file = read_siv(&preset_path)?;
    let binders: Vec<&BinderDecl> = file
        .declarations
        .iter()
        .filter_map(|d| match d {
            Declaration::Binder(b) => Some(b),
            _ => None,
        })
        .collect();
    if binders.len() > 1 {
        return Err(PkgError::MultipleProjectDeclarations {
            path: preset_path,
            kind: "binder",
            names: binders.iter().map(|b| b.name.clone()).collect(),
        });
    }
    let binder = binders
        .into_iter()
        .next()
        .cloned()
        .ok_or_else(|| PkgError::MissingProjectFile(preset_path.clone()))?;

    Ok(LoadedPreset {
        root: dir.to_path_buf(),
        manifest,
        file,
        binder,
    })
}

fn resolve_dep_path(
    project_root: &Path,
    base_dir: &Path,
    dep_name: &str,
    spec: &DepSpec,
    snapshot: bool,
) -> Result<PathBuf> {
    if spec.path.is_some() && spec.git.is_some() {
        return Err(PkgError::UnsupportedDepSource {
            name: format!("{dep_name} (specify either `path` or `git`, not both)"),
        });
    }
    if let Some(ref rel) = spec.path {
        if spec.rev.is_some() || spec.subdir.is_some() {
            return Err(PkgError::UnsupportedDepSource {
                name: format!("{dep_name} (`path` dependency cannot specify `rev` or `subdir`)"),
            });
        }
        let p = Path::new(rel);
        return Ok(if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        });
    }
    if let Some(ref url) = spec.git {
        if url.starts_with('-') {
            return Err(PkgError::GitFetchFailed {
                name: dep_name.to_string(),
                url: url.clone(),
                detail: "git URL must not start with '-'".to_string(),
            });
        }
        if let Some(ref target_rev) = spec.rev
            && target_rev.starts_with('-')
        {
            return Err(PkgError::GitFetchFailed {
                name: dep_name.to_string(),
                url: url.clone(),
                detail: format!("git rev '{target_rev}' must not start with '-'"),
            });
        }
        let rev = &spec.rev;
        let subdir = &spec.subdir;
        let safe_name: String = dep_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let url_tag = stable_url_hash(url);
        let cache_dir = project_root
            .join(".siv/git-cache")
            .join(format!("{safe_name}-{url_tag}"));
        if !cache_dir.join(".git").exists() {
            if let Some(parent) = cache_dir.parent() {
                fs::create_dir_all(parent).map_err(|source| PkgError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            let out = run_git(
                &[
                    "clone",
                    "--quiet",
                    "--",
                    url,
                    cache_dir.to_str().unwrap_or(""),
                ],
                git_network_timeout(),
            )
            .map_err(|detail| PkgError::GitFetchFailed {
                name: dep_name.to_string(),
                url: url.clone(),
                detail,
            })?;
            if !out.success() {
                return Err(PkgError::GitFetchFailed {
                    name: dep_name.to_string(),
                    url: url.clone(),
                    detail: git_failure_detail(&out),
                });
            }
        } else {
            let cache = cache_dir.to_str().unwrap_or("");
            match run_git(
                &[
                    "-C", cache, "fetch", "--quiet", "--prune", "--tags", "origin",
                ],
                git_network_timeout(),
            ) {
                Ok(out) if !out.success() => {
                    eprintln!(
                        "warning: git fetch failed for dependency '{dep_name}' ({url}): {}; using cached clone",
                        git_failure_detail(&out)
                    );
                }
                Err(e) => {
                    eprintln!(
                        "warning: git fetch failed for dependency '{dep_name}' ({url}): {e}; using cached clone"
                    );
                }
                _ => {}
            }
            if rev.is_none() {
                // Advance default branch HEAD when no explicit `rev` is pinned
                if git_succeeds(&[
                    "-C",
                    cache,
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "refs/remotes/origin/HEAD^{commit}",
                ]) {
                    let _ = run_git(
                        &[
                            "-C",
                            cache,
                            "checkout",
                            "--quiet",
                            "--detach",
                            "refs/remotes/origin/HEAD",
                        ],
                        GIT_LOCAL_TIMEOUT,
                    );
                }
            }
        }
        if let Some(target_rev) = rev {
            // If `target_rev` names a remote branch on `origin`, check out `refs/remotes/origin/<rev>`
            // so moving branches always advance to the newly fetched tip instead of staying pinned to
            // the stale local branch created during the initial clone.
            let cache = cache_dir.to_str().unwrap_or("");
            let remote_ref = format!("refs/remotes/origin/{target_rev}");
            let is_remote_branch = git_succeeds(&[
                "-C",
                cache,
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{remote_ref}^{{commit}}"),
            ]);
            let checkout_target = if is_remote_branch {
                remote_ref.as_str()
            } else {
                target_rev.as_str()
            };
            let out = run_git(
                &[
                    "-C",
                    cache,
                    "checkout",
                    "--quiet",
                    "--detach",
                    checkout_target,
                ],
                GIT_LOCAL_TIMEOUT,
            )
            .map_err(|detail| PkgError::GitFetchFailed {
                name: dep_name.to_string(),
                url: url.clone(),
                detail,
            })?;
            if !out.success() {
                return Err(PkgError::GitFetchFailed {
                    name: dep_name.to_string(),
                    url: url.clone(),
                    detail: git_failure_detail(&out),
                });
            }
            if snapshot {
                // A 40-digit abbreviation may resolve in a SHA-256 repository.
                // Verify the actual commit even when a branch shares the pin's name.
                let matches = run_git(
                    &["-C", cache, "rev-parse", "--verify", "HEAD"],
                    GIT_LOCAL_TIMEOUT,
                )
                .is_ok_and(|out| {
                    out.success()
                        && out
                            .stdout
                            .trim_ascii()
                            .eq_ignore_ascii_case(target_rev.as_bytes())
                });
                if !matches {
                    return Err(PkgError::SnapshotDependency(format!(
                        "dependency {dep_name} did not resolve to its pinned commit"
                    )));
                }
            }
        }
        return match subdir {
            Some(sub) => {
                let canonical_root = cache_dir.canonicalize().map_err(|source| PkgError::Io {
                    path: cache_dir.clone(),
                    source,
                })?;
                let joined = cache_dir.join(sub);
                let canonical_sub = joined.canonicalize().map_err(|source| PkgError::Io {
                    path: joined.clone(),
                    source,
                })?;
                if !canonical_sub.starts_with(&canonical_root) {
                    return Err(PkgError::GitFetchFailed {
                        name: dep_name.to_string(),
                        url: url.clone(),
                        detail: format!(
                            "git dependency subdir '{sub}' escapes repository root '{}'",
                            canonical_root.display()
                        ),
                    });
                }
                Ok(canonical_sub)
            }
            None => Ok(cache_dir),
        };
    }
    Err(PkgError::UnsupportedDepSource {
        name: dep_name.to_string(),
    })
}

/// Ensures a manifest-declared path stays within `base_dir`, rejecting absolute paths,
/// lexical `..` escapes, and symlinks that resolve outside `base_dir`.
fn contain_within_dir(base_dir: &Path, rel: &str) -> Result<PathBuf> {
    let rel_path = Path::new(rel);
    let mut depth: usize = 0;
    for comp in rel_path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                return Err(PkgError::PathEscapesPackage {
                    package_dir: base_dir.to_path_buf(),
                    path: rel.to_string(),
                });
            }
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                if depth == 0 {
                    return Err(PkgError::PathEscapesPackage {
                        package_dir: base_dir.to_path_buf(),
                        path: rel.to_string(),
                    });
                }
                depth -= 1;
            }
        }
    }
    let joined = base_dir.join(rel_path);
    if let (Ok(canon_base), Ok(canon_target)) = (base_dir.canonicalize(), joined.canonicalize()) {
        if !canon_target.starts_with(&canon_base) {
            return Err(PkgError::PathEscapesPackage {
                package_dir: base_dir.to_path_buf(),
                path: rel.to_string(),
            });
        }
        return Ok(canon_target);
    }
    Ok(joined)
}

fn package_origin(
    project_root: &Path,
    dep_name: &str,
    spec: &DepSpec,
    pkg_dir: &Path,
    kind: PackageKind,
) -> Result<PackageOrigin> {
    if let Some(url) = &spec.git {
        return Ok(PackageOrigin::External {
            description: format!("git dependency '{dep_name}' ({url})"),
        });
    }
    path_origin(
        project_root,
        pkg_dir,
        kind,
        &format!("path dependency '{dep_name}'"),
    )
}

/// Discovery is a naming convention, not proof of location. A symlink can
/// redirect the package directory or just the manifest that selects its command.
fn path_origin(
    project_root: &Path,
    pkg_dir: &Path,
    kind: PackageKind,
    source: &str,
) -> Result<PackageOrigin> {
    let resolve = |path: &Path| {
        path.canonicalize().map_err(|source| PkgError::Io {
            path: path.to_path_buf(),
            source,
        })
    };
    let root = resolve(project_root)?;
    let cache_path = root.join(".siv/git-cache");
    let cache = match cache_path.canonicalize() {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => cache_path,
        Err(source) => {
            return Err(PkgError::Io {
                path: cache_path,
                source,
            });
        }
    };
    for path in [
        resolve(pkg_dir)?,
        resolve(&pkg_dir.join(kind.manifest_filename()))?,
    ] {
        let reason = if path.starts_with(&cache) {
            "inside .siv/git-cache"
        } else if !path.starts_with(&root) {
            "outside the project root"
        } else {
            continue;
        };
        return Ok(PackageOrigin::External {
            description: format!("{source} ('{}', {reason})", path.display()),
        });
    }
    Ok(PackageOrigin::InRepo)
}

impl LoadedProject {
    /// Enforces unique Fact Store extractor identity (`[package].name`) across configured
    /// aliases (ADR-012 amendment 10):
    /// - Two `[extractors.<alias>]` entries in `siv/runtime.toml` cannot resolve to the same
    ///   extractor `[package].name` (otherwise one alias would prune the other's cached scopes).
    /// - Two `[extractors]` entries in `siv/deps.toml` cannot resolve to the same `[package].name`.
    ///
    /// Standalone dependencies must all be configured under their declared aliases.
    /// Bundled ruleset extractors and unconfigured `siv/extractors/*` packages are opt-in and only
    /// participate when configured in `siv/runtime.toml`.
    pub fn check_extractor_identities(&self) -> Result<()> {
        validate_extractor_identities(&self.deps, &self.runtime, &self.extractors)
    }

    /// Enforces the `trusted` boundary (ADR-012 amendment 3): an extractor configured in
    /// `siv/runtime.toml` that comes from an external package only runs when its entry sets
    /// `trusted = true`. In-repo extractors need no flag. Fails closed with the exact config to add.
    pub fn check_extractor_trust(&self) -> Result<()> {
        for (name, cfg) in &self.runtime.extractors {
            let Some(ext) = self.extractors.get(name) else {
                continue; // reported separately as a runtime.toml/deps.toml mismatch
            };
            if let PackageOrigin::External { description } = &ext.origin
                && !cfg.trusted
            {
                let table = extractor_table(name);
                return Err(PkgError::UntrustedExtractor {
                    name: name.clone(),
                    origin: description.clone(),
                    table,
                });
            }
        }
        Ok(())
    }

    /// Enforces the `trusted` boundary for external `formal` (subprocess) Back-ends (ADR-005):
    /// a `formal` Back-end belonging to an active rule in an external ruleset only runs when
    /// `[backends."<ruleset>/<backend_id>"]` sets `trusted = true` in `siv/runtime.toml`.
    /// Sandboxed WASM (`programmatic`) Back-ends and in-repo `formal` Back-ends need no flag.
    /// Fails closed with the exact config to add.
    pub fn check_backend_trust(&self) -> Result<()> {
        let active_rules: Option<std::collections::BTreeSet<String>> = self
            .ruleset
            .as_ref()
            .map(|rs| rs.uses.iter().map(|u| u.rule.as_dotted()).collect());
        for (rs_name, rs) in &self.rulesets {
            let PackageOrigin::External { description } = &rs.origin else {
                continue;
            };
            for lb in &rs.backends {
                if !matches!(lb.manifest.execution, BackendExecution::Formal { .. }) {
                    continue;
                }
                if let Some(active) = &active_rules
                    && !active.contains(&lb.manifest.rule)
                {
                    continue;
                }
                let key = format!("{rs_name}/{}", lb.manifest.id);
                let trusted = self
                    .runtime
                    .backends
                    .get(&key)
                    .is_some_and(|cfg| cfg.trusted);
                if !trusted {
                    let table = format!("[backends.\"{key}\"]");
                    return Err(PkgError::UntrustedBackend {
                        ruleset: rs_name.clone(),
                        backend_id: lb.manifest.id.clone(),
                        origin: description.clone(),
                        table,
                    });
                }
            }
        }
        Ok(())
    }
}

/// Wall-clock budgets for `git` (ADR-005 amendment 4: no unbounded external process).
const GIT_LOCAL_TIMEOUT: Duration = Duration::from_secs(60);
const GIT_DEFAULT_NETWORK_TIMEOUT: Duration = Duration::from_secs(600);

/// Budget for `git clone` / `git fetch`; `SIV_GIT_TIMEOUT_SECS` overrides the 10 minute default.
fn git_network_timeout() -> Duration {
    std::env::var("SIV_GIT_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map(Duration::from_secs)
        .unwrap_or(GIT_DEFAULT_NETWORK_TIMEOUT)
}

/// Runs `git <args>` through the unified subprocess runner: bounded time, process-group kill,
/// scrubbed environment. Variables `git` legitimately needs (credentials agents, proxies, CA
/// bundles, `GIT_*` configuration) are forwarded explicitly; interactive prompts are disabled so a
/// missing credential fails fast instead of hanging. `Err` carries a user-facing detail string.
fn run_git(
    args: &[&str],
    timeout: Duration,
) -> std::result::Result<siv_process::SubprocessOutput, String> {
    let env = siv_process::EnvPolicy::default()
        .pass([
            "USER",
            "LOGNAME",
            "SSH_AUTH_SOCK",
            "SSH_ASKPASS",
            "XDG_CONFIG_HOME",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "CURL_CA_BUNDLE",
            "REQUESTS_CA_BUNDLE",
        ])
        .pass_prefix(["GIT_"])
        .set("GIT_TERMINAL_PROMPT", "0");
    let spec = siv_process::SubprocessSpec::new("git", args)
        .timeout(timeout)
        .env(env)
        // `git` (and the ssh/https helpers it spawns) legitimately maps large pack files.
        .address_space_limit(siv_process::AddressSpaceLimit::Unlimited);
    siv_process::run_subprocess(&spec).map_err(|e| e.to_string())
}

fn git_succeeds(args: &[&str]) -> bool {
    run_git(args, GIT_LOCAL_TIMEOUT).is_ok_and(|o| o.success())
}

fn git_failure_detail(out: &siv_process::SubprocessOutput) -> String {
    let stderr = out.stderr.trim();
    if out.timed_out || stderr.is_empty() {
        format!("git {}", out.failure_summary())
    } else {
        stderr.to_string()
    }
}

fn stable_url_hash(url: &str) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for &b in url.as_bytes() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_mul(0x100000001b3);
        h2 ^= u64::from(b);
    }
    format!("{h1:016x}{h2:016x}")
}

/// Read SIV syntax in a package or other source file outside the consumer policy path.
pub fn read_siv(path: &Path) -> Result<SivFile> {
    check_siv(parse_siv(path)?)
}

fn check_siv(file: SivFile) -> Result<SivFile> {
    if let Some(governance) = file
        .declarations
        .iter()
        .find_map(|declaration| match declaration {
            Declaration::Governance(governance) => Some(governance),
            _ => None,
        })
    {
        return Err(PkgError::MisplacedGovernance {
            span: governance.span.clone(),
        });
    }
    Ok(file)
}

/// The exact scenario inputs used both for replay and for the L2 artifact key.
/// Capture bytes once so later edits cannot be credited as tested.
#[derive(Default)]
pub struct ScenarioSuite {
    pub files: Vec<ScenarioSource>,
}

pub struct ScenarioSource {
    pub path: PathBuf,
    pub source: String,
}

impl ScenarioSource {
    pub fn parse(&self) -> Result<SivFile> {
        check_siv(parse_file(&self.path.to_string_lossy(), &self.source)?)
    }

    /// Require attributable failures in `l2/scenarios`, including on the protected base.
    /// Active package consumers additionally enforce `ScenarioSuite::parse_current`.
    pub fn parse_with_named_expectations(&self) -> Result<SivFile> {
        let file = self.parse()?;
        for declaration in &file.declarations {
            if let Declaration::Scenario(sc) = declaration
                && matches!(sc.expect, ScenarioExpect::Fail)
            {
                return Err(siv_lang::LangError::Type {
                    span: sc.span.clone(),
                    message:
                        "name the failing rules with 'expect { rule.name: fail }' in l2/scenarios/"
                            .into(),
                }
                .into());
            }
        }
        Ok(file)
    }
}

impl ScenarioSuite {
    const LEGACY: [&'static str; 3] = ["positive", "negative", "mutants"];

    pub fn load(root: &Path) -> Result<Self> {
        let l2 = root.join("l2");
        // Never silently drop authored cases when a package is partially migrated.
        for old in Self::LEGACY {
            let path = l2.join(old);
            if path.try_exists().map_err(|source| PkgError::Io {
                path: path.clone(),
                source,
            })? {
                return Err(PkgError::LegacyScenarioDirectory(path));
            }
        }
        Self::load_dir(l2.join("scenarios"))
    }

    /// Parse the current authored suite without allowing test data to provide
    /// declarations missing from the production package. Runtime tier lookup
    /// must reject the same evidence as certification.
    pub fn parse_current(&self) -> Result<Vec<SivFile>> {
        let mut files = Vec::with_capacity(self.files.len());
        for entry in &self.files {
            let file = entry.parse_with_named_expectations()?;
            for declaration in &file.declarations {
                let span = match declaration {
                    Declaration::Scenario(_) => continue,
                    Declaration::Metamodel(d) => &d.span,
                    Declaration::Predicate(d) => &d.span,
                    Declaration::Rule(d) => &d.span,
                    Declaration::OpaqueRule(d) => &d.span,
                    Declaration::Ruleset(d) => &d.span,
                    Declaration::Binder(d) => &d.span,
                    Declaration::Exceptions(d) => &d.span,
                    Declaration::Governance(d) => &d.span,
                };
                return Err(siv_lang::LangError::Type {
                    span: span.clone(),
                    message: "l2/scenarios/ accepts only scenario declarations. Move model and rule definitions into files listed in siv.ruleset.toml".into(),
                }.into());
            }
            files.push(file);
        }
        Ok(files)
    }

    /// Read protected inputs only. An old base is replayable during a migration, but
    /// never eligible for new certification or for computing a current certificate key.
    pub fn load_original(root: &Path) -> Result<Vec<(&'static str, Self)>> {
        Self::LEGACY
            .into_iter()
            .chain(["scenarios"])
            .map(|name| Ok((name, Self::load_dir(root.join("l2").join(name))?)))
            .collect()
    }

    fn load_dir(dir: PathBuf) -> Result<Self> {
        let mut suite = Self::default();
        let io = |source| PkgError::Io {
            path: dir.clone(),
            source,
        };
        if dir.try_exists().map_err(io)? {
            let mut paths = Vec::new();
            for entry in fs::read_dir(&dir).map_err(io)? {
                let path = entry.map_err(io)?.path();
                if path.extension().is_some_and(|ext| ext == "siv") {
                    paths.push(path);
                }
            }
            paths.sort();
            for path in paths {
                let source = fs::read_to_string(&path).map_err(|source| PkgError::Io {
                    path: path.clone(),
                    source,
                })?;
                suite.files.push(ScenarioSource { path, source });
            }
        }
        Ok(suite)
    }
}

fn reject_governance_in_other_project_files(siv_dir: &Path) -> Result<()> {
    use siv_lang::lexer::{TokenKind, tokenize};

    let files = fs::read_dir(siv_dir).map_err(|source| PkgError::Io {
        path: siv_dir.to_path_buf(),
        source,
    })?;
    for entry in files {
        let entry = entry.map_err(|source| PkgError::Io {
            path: siv_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("siv")
            || matches!(
                entry.file_name().to_str(),
                Some("governance.siv" | "binder.siv" | "ruleset.siv" | "exceptions.siv")
            )
            || !path.is_file()
        {
            continue;
        }

        // These files might only be snippets or import targets. The normal loader
        // diagnoses other syntax errors if the project actually loads the file.
        let Ok(source) = fs::read_to_string(&path) else {
            continue;
        };
        if !source.contains("governance") {
            continue;
        }
        let Ok(tokens) = tokenize(&path.to_string_lossy(), &source) else {
            continue;
        };
        let mut depth = 0usize;
        for window in tokens.windows(3) {
            match &window[0].kind {
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => depth = depth.saturating_sub(1),
                TokenKind::Ident(keyword)
                    if keyword == "governance"
                        && depth == 0
                        && matches!(window[1].kind, TokenKind::Ident(_))
                        && window[2].kind == TokenKind::LBrace =>
                {
                    return Err(PkgError::MisplacedGovernance {
                        span: window[0].span.clone(),
                    });
                }
                _ => {}
            }
        }
    }
    Ok(())
}

pub fn load_project_governance(path: &Path) -> Result<Option<GovernanceDecl>> {
    match fs::symlink_metadata(path) {
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(PkgError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(PkgError::InvalidGovernanceFile(path.to_path_buf()));
        }
        Ok(_) => {}
    }

    let file = parse_siv(path)?;
    if file.declarations.len() == 1
        && let Some(Declaration::Governance(governance)) = file.declarations.into_iter().next()
    {
        return Ok(Some(governance));
    }
    Err(PkgError::InvalidGovernanceFile(path.to_path_buf()))
}

fn parse_siv(path: &Path) -> Result<SivFile> {
    let src = fs::read_to_string(path).map_err(|source| PkgError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let display = path.to_string_lossy().to_string();
    Ok(parse_file(&display, &src)?)
}

fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    read_toml_checked(path, |_, _| Ok(()))
}

/// Parses a manifest after running `precheck` on its raw TOML table, so keys that were removed from
/// the v1 surface fail with an actionable [`PkgError::UnsupportedInV1`] rather than a generic
/// `deny_unknown_fields` error.
fn read_toml_checked<T: serde::de::DeserializeOwned>(
    path: &Path,
    precheck: fn(&Path, &toml::Table) -> Result<()>,
) -> Result<T> {
    let src = fs::read_to_string(path).map_err(|source| PkgError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let toml_err = |source| PkgError::Toml {
        path: path.to_path_buf(),
        source: Box::new(source),
    };
    precheck(path, &src.parse::<toml::Table>().map_err(toml_err)?)?;
    toml::from_str(&src).map_err(toml_err)
}

fn unsupported_in_v1(path: &Path, feature: &str, hint: &str) -> PkgError {
    PkgError::UnsupportedInV1 {
        path: path.to_path_buf(),
        feature: feature.to_string(),
        hint: hint.to_string(),
    }
}

/// `siv/deps.toml`: rejects `[templates]` and registry (`version`) dependencies (both v2).
fn reject_unsupported_dep_keys(path: &Path, table: &toml::Table) -> Result<()> {
    if table.contains_key("solver") {
        return Err(PkgError::MisplacedSolver(path.to_path_buf()));
    }
    if table.contains_key("templates") {
        return Err(unsupported_in_v1(
            path,
            "`[templates]` (System Templates)",
            "remove the table; declare rulesets, presets and extractors individually",
        ));
    }
    for section in ["rulesets", "presets", "extractors"] {
        let Some(entries) = table.get(section).and_then(toml::Value::as_table) else {
            continue;
        };
        for (name, spec) in entries {
            let is_version_dep = match spec {
                toml::Value::String(_) => true,
                toml::Value::Table(t) => t.contains_key("version"),
                _ => false,
            };
            if is_version_dep {
                return Err(unsupported_in_v1(
                    path,
                    &format!("`version` dependency '{name}' in [{section}] (package registry)"),
                    "use `path = \"...\"` or `git = \"...\"` instead",
                ));
            }
        }
    }
    Ok(())
}

/// `siv/runtime.toml`: rejects `[probes]` / `[probes.dynamic]` (Dynamic Probes are v2).
fn reject_unsupported_runtime_keys(path: &Path, table: &toml::Table) -> Result<()> {
    if table.contains_key("probes") {
        return Err(unsupported_in_v1(
            path,
            "`[probes]` (Dynamic Probes)",
            "remove the table; v1 runs the static regime only",
        ));
    }
    if let Some(extractors) = table.get("extractors").and_then(toml::Value::as_table) {
        for (name, cfg) in extractors {
            if let Some(options) = cfg.as_table().and_then(|t| t.get("options")) {
                check_extractor_options(path, name, options)?;
            }
        }
    }
    Ok(())
}

/// `[extractors.<name>.options]` is handed to the extractor as JSON (ADR-012 payload v1): it must
/// be a table and contain nothing JSON cannot carry. TOML datetimes and non-finite floats are
/// rejected (fail closed, naming the extractor and the key path) instead of being coerced; the
/// user writes a string instead.
fn check_extractor_options(path: &Path, extractor: &str, options: &toml::Value) -> Result<()> {
    let err = |key_path: &str, detail: &str| PkgError::InvalidExtractorOption {
        path: path.to_path_buf(),
        extractor: extractor.to_string(),
        key_path: key_path.to_string(),
        detail: detail.to_string(),
    };
    fn walk(
        value: &toml::Value,
        key_path: &str,
        err: &dyn Fn(&str, &str) -> PkgError,
    ) -> Result<()> {
        match value {
            toml::Value::Datetime(_) => Err(err(
                key_path,
                "is a TOML datetime, which has no JSON equivalent; write it as a string instead",
            )),
            toml::Value::Float(f) if !f.is_finite() => Err(err(
                key_path,
                "is a non-finite float (nan/inf), which JSON cannot represent",
            )),
            toml::Value::Table(t) => {
                for (k, v) in t {
                    walk(v, &format!("{key_path}.{k}"), err)?;
                }
                Ok(())
            }
            toml::Value::Array(items) => {
                for (i, v) in items.iter().enumerate() {
                    walk(v, &format!("{key_path}[{i}]"), err)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    if !options.is_table() {
        return Err(err(
            "options",
            &format!(
                "must be a table ([extractors.{extractor}.options]), found {}",
                options.type_str()
            ),
        ));
    }
    walk(options, "options", &err)
}

/// `backend.toml`: rejects the `dynamic` / `live` regimes (Dynamic Probes are v2).
fn reject_unsupported_backend_keys(path: &Path, table: &toml::Table) -> Result<()> {
    if table.contains_key("error_direction") {
        return Err(unsupported_in_v1(
            path,
            "`error_direction`",
            "remove this key. Opaque backends must match every scenario expectation, including in the `soundy_static` regime",
        ));
    }
    if let Some(regime @ ("dynamic" | "live")) = table.get("regime").and_then(toml::Value::as_str) {
        return Err(unsupported_in_v1(
            path,
            &format!("`regime = \"{regime}\"` (Dynamic Probes)"),
            "v1 back-ends run in the `exact_static` or `soundy_static` regime",
        ));
    }
    Ok(())
}

/// `siv.extractor.toml`: rejects `[extractor] wasm` (WASM extractors are v2).
fn reject_unsupported_extractor_keys(path: &Path, table: &toml::Table) -> Result<()> {
    if table
        .get("extractor")
        .and_then(toml::Value::as_table)
        .is_some_and(|t| t.contains_key("wasm"))
    {
        return Err(unsupported_in_v1(
            path,
            "`extractor.wasm` (WASM extractors)",
            "use `command = [...]` to run a CLI extractor",
        ));
    }
    Ok(())
}

fn extractor_table(name: &str) -> String {
    if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        format!("[extractors.{name}]")
    } else {
        format!("[extractors.{name:?}]")
    }
}

fn validate_extractor_identities(
    deps: &DepsManifest,
    runtime: &RuntimeManifest,
    extractors: &BTreeMap<String, LoadedExtractor>,
) -> Result<()> {
    let mut runtime_by_pkg: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for rt_alias in runtime.extractors.keys() {
        if let Some(ext) = extractors.get(rt_alias) {
            runtime_by_pkg
                .entry(ext.manifest.package.name.as_str())
                .or_default()
                .push(rt_alias.clone());
        }
    }
    for (package_name, aliases) in runtime_by_pkg {
        if aliases.len() > 1 {
            return Err(PkgError::DuplicateExtractorIdentity {
                package_name: package_name.to_string(),
                aliases,
                config_file: "siv/runtime.toml",
            });
        }
    }

    let mut deps_by_pkg: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for dep_alias in deps.extractors.keys() {
        if let Some(ext) = extractors.get(dep_alias) {
            deps_by_pkg
                .entry(ext.manifest.package.name.as_str())
                .or_default()
                .push(dep_alias.clone());
        }
    }
    for (package_name, aliases) in deps_by_pkg {
        if aliases.len() > 1 {
            return Err(PkgError::DuplicateExtractorIdentity {
                package_name: package_name.to_string(),
                aliases,
                config_file: "siv/deps.toml",
            });
        }
    }

    // Require activation before resolving any binder selector. An unconfigured
    // dependency can neither supply an input nor make another producer ambiguous.
    for name in deps.extractors.keys() {
        if !runtime.extractors.contains_key(name) {
            return Err(PkgError::MissingExtractorActivation {
                name: name.clone(),
                table: extractor_table(name),
            });
        }
    }
    Ok(())
}
